---
title: "roll search"
description: "Every command for search clusters, indexes, keys, crawlers and moving in from another search engine."
---

The 75 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll search clusters list

List clusters (--deleted: recently deleted ones, kept for restoring).

```text
roll search clusters list [OPTIONS]
```

- `--deleted`: Recently deleted clusters, with when each is purged

## roll search clusters create

Create a cluster. Its password is printed once.

```text
roll search clusters create [OPTIONS] <NAME>
```

- `--flavor <FLAVOR>`: `elasticsearch` (default) or `opensearch`
- `--idle <IDLE>`: Seconds without requests before scaling to zero; 0 = always loaded
- `--max-in-flight <MAX_IN_FLIGHT>`: Requests running at once
- `--max-body-mb <MAX_BODY_MB>`: Largest request body, in MiB (`http.max_content_length`)
- `--destructive-requires-name <DESTRUCTIVE_REQUIRES_NAME>`: Default of `action.destructive_requires_name` (Elasticsearch's default: true) [possible values: true, false]
- `--protected [<PROTECTED>]`: Only the project's admins and owners change its data (`--protected false`: its developers too, the default) [possible values: true, false]
- `--project <PROJECT>`: Make it in this workspace project (id or name), as its home: your role there decides (admin or owner), and its members reach it by theirs. Without it, the cluster is yours
- `--no-backups`: Without the daily snapshot policy new clusters get (`cloud-snapshot-policy`)

## roll search clusters show

Show a cluster: state, URL, indices, branches.

```text
roll search clusters show [OPTIONS] <CLUSTER>
```

## roll search clusters set

Change settings.

```text
roll search clusters set [OPTIONS] <CLUSTER>
```

- `--flavor <FLAVOR>`
- `--idle <IDLE>`
- `--max-in-flight <MAX_IN_FLIGHT>`
- `--max-body-mb <MAX_BODY_MB>`
- `--destructive-requires-name <DESTRUCTIVE_REQUIRES_NAME>`: Default of `action.destructive_requires_name` [possible values: true, false]
- `--protected [<PROTECTED>]`: Only the project's admins and owners change its data; `--protected false` lets its developers too (an admin's change) [possible values: true, false]
- `--allow <CIDR[=DESCRIPTION]>`: Let only these networks reach the cluster's endpoint (repeat it; replaces the list): a CIDR or an address, optionally `=description` (`--allow 203.0.113.0/24=office`). The dashboard and `roll search` aren't filtered
- `--allow-any`: Let any address reach the endpoint again (clears the allowlist)
- `--spend-cap <USD>`: The most a UTC month may cost, in US dollars: past it the endpoint answers 429 until the month ends or the cap goes up (off unless set)
- `--no-spend-cap`: Remove the spend cap
- `--history <HISTORY>`: How far back it can be reset or branched (90m, 7d; up to the node's maximum), or `default` for the node's
- `--keep`: Keep a reset's undo copy instead of deleting it when it expires

## roll search clusters delete

Delete a cluster (restorable for the node's window, 7 days by default; branches keep their data).

```text
roll search clusters delete [OPTIONS] <CLUSTER>
```

## roll search clusters restore

Bring a deleted cluster back as it was (`list --deleted` shows the id).

```text
roll search clusters restore [OPTIONS] <ID>
```

- `<ID>`: The deleted cluster's id (`srch_…`)
- `--name <NAME>`: Restore under this name (its own is taken by another cluster)

## roll search clusters branch

Branch a cluster: an instant copy, optionally of a past point in time.

```text
roll search clusters branch [OPTIONS] <CLUSTER> <NAME>
```

- `--at <AT>`: Unix seconds, or how long ago (30s, 15m, 2h, 1d)

## roll search clusters password

New password (printed once); the old one stops working at once. With --secret it's kept in roll secrets instead, written as you, and printed to nobody.

```text
roll search clusters password [OPTIONS] <CLUSTER>
```

- `--secret <ENV/KEY>`: Keep it in this secret of the cluster's project: ENV/KEY or ENV/folder/KEY
- `--tag <TAGS>`: The secret's tags (repeat): `sensitive` stops reveals and keeps `roll run` working
- `--no-rotate`: Store the current password without rotating it (a store that failed after its rotation)

## roll search clusters unload

Scale to zero now (the next request wakes it).

```text
roll search clusters unload [OPTIONS] <CLUSTER>
```

## roll search clusters url

Print the URL (with credentials when given --password).

```text
roll search clusters url [OPTIONS] <CLUSTER>
```

- `--password <PASSWORD>`: Embed this password: `https://<name>:<password>@host:port`

## roll search clusters indices

List indices: health, docs, size.

```text
roll search clusters indices [OPTIONS] <CLUSTER>
```

## roll search clusters usage

Usage and cost, next to Elastic Cloud and Amazon OpenSearch Service.

```text
roll search clusters usage [OPTIONS] <CLUSTER>
```

- `--days <DAYS>`: [default: 30]

## roll search reset

Put a cluster back in place, under its own name, URL and password: to a moment inside its history window (`--at`: its indices as they were then; users, keys and settings as they are; what it holds now kept as an undo copy, printed), or to a copy of it (`--from`: an undo copy, which undoes such a reset, or a branch of it made without `--at`).

```text
roll search reset [OPTIONS] <CLUSTER>
```

- `--at <AT>`: Unix seconds, or how long ago (30s, 15m, 2h, 1d)
- `--from <FROM>`: The copy to put back: its name or id

## roll search request

Run one REST request, e.g. `roll search request app GET /_cat/indices?v`.

```text
roll search request [OPTIONS] <CLUSTER> <METHOD> <PATH> [BODY]
```

- `<METHOD>`: GET, POST, PUT, DELETE or HEAD
- `<PATH>`: Path and query, e.g. `/products/_search?q=title:shoes`
- `[BODY]`: Request body: JSON, NDJSON for `_bulk`, `@file` to read a file, or `-` for stdin

## roll search esql

Run a read-only ES|QL query, e.g. `roll search esql app 'FROM logs-* | STATS count = COUNT(*)'`: nothing is written or kept, and every index it reads is checked against what the token reaches.

```text
roll search esql [OPTIONS] <CLUSTER> <QUERY>
```

- `<QUERY>`: The query: inline, `@file` or `-` for stdin
- `--index <INDEX>`: Run it as this index's reader (an index expression) instead of the cluster's

## roll search index show

Mappings, settings and aliases.

```text
roll search index show [OPTIONS] <CLUSTER> <INDEX>
```

## roll search index create

Create an index (`{"mappings": …, "settings": …}`), or with `--preset app` one that makes any JSON pushed to it searchable (typos, prefixes, facets, highlights) with no mapping written, and its search application `<index>-search`.

```text
roll search index create [OPTIONS] <CLUSTER> <INDEX> [BODY]
```

- `--preset <PRESET>`: app: app search with no mapping written [possible values: app]

## roll search index delete

Delete an index and its documents.

```text
roll search index delete [OPTIONS] <CLUSTER> <INDEX>
```

## roll search index mapping

Add fields to the mapping (`{"properties": …}`).

```text
roll search index mapping [OPTIONS] <CLUSTER> <INDEX> <BODY>
```

## roll search index search

Search (an index expression: `logs-*`, `a,b`); a body, or `--q` for a query string.

```text
roll search index search [OPTIONS] <CLUSTER> <INDEX> [BODY]
```

- `--q <Q>`: Lucene query string (`title:shoes`)
- `--size <SIZE>`

## roll search index bulk

Index documents from NDJSON (`{"index":{"_id":"1"}}` lines, each followed by a document).

```text
roll search index bulk [OPTIONS] <CLUSTER> <INDEX> <BODY>
```

- `--refresh`: Make the documents searchable before returning

## roll search index delete-by-query

Delete the documents a query matches (`{"query": …}`).

```text
roll search index delete-by-query [OPTIONS] <CLUSTER> <INDEX> <BODY>
```

## roll search index evaluate

Score one or two search configurations against judged queries (`_rank_eval`, nDCG@10 unless --metric says) and compare them query by query; for CI, --fail-below and --fail-on-worse exit non-zero.

```text
roll search index evaluate [OPTIONS] --config <CONFIGS> <CLUSTER> <INDEX>
```

- `--judgments <JUDGMENTS>`: Judged queries: JSON (`[{query, ratings: [{_id, rating}]}]`) or CSV with a header (`query,_id,rating`, `doc_id` or `docid` for `_id`), as `@file` or `-`
- `--judgments-list <JUDGMENTS_LIST>`: Or a judgment list stored in the cluster (`roll search judgments put`)
- `--judgment-id <JUDGMENT_ID>`: Or, on an OpenSearch-flavor cluster, a Search Relevance Workbench judgment list's id
- `--config <CONFIGS>`: A configuration (repeat once to compare): `{name?, request | template, query_param?}`, a search body with `{{query}}` where each query goes, or a search template
- `--metric <METRIC>`: A `_rank_eval` metric (`{"precision": {"k": 5}}`)
- `--fail-below <FAIL_BELOW>`: Fail when the last configuration scores below this
- `--fail-on-worse`: Fail when the second configuration scores below the first

## roll search index settings get

The index's settings (`--defaults`: with every default).

```text
roll search index settings get [OPTIONS] <CLUSTER> <INDEX>
```

- `--defaults`

## roll search index settings set

Change settings: `key=value` pairs (`index.roll.suggestions.enabled=true`; a value is JSON when it parses, `null` resets) or one JSON body (inline, `@file` or `-`).

```text
roll search index settings set [OPTIONS] <CLUSTER> <INDEX> <SETTINGS>...
```

## roll search synonyms list

The cluster's synonyms sets and how many rules each holds.

```text
roll search synonyms list [OPTIONS] <CLUSTER>
```

## roll search synonyms get

A set's rules.

```text
roll search synonyms get [OPTIONS] <CLUSTER> <SET>
```

## roll search synonyms put

Create or replace a set from a file (`@file` or `-` for stdin also work): Solr-format lines (`couch, sofa` or `ny => new york`; `#` comments), or Elasticsearch's JSON (an array of rules or `{"synonyms_set": […]}`). Indices using the set reload it.

```text
roll search synonyms put [OPTIONS] <CLUSTER> <SET> <FILE>
```

## roll search synonyms delete

Delete a set (refused while an index uses it).

```text
roll search synonyms delete [OPTIONS] <CLUSTER> <SET>
```

## roll search rules list

The cluster's query rulesets.

```text
roll search rules list [OPTIONS] <CLUSTER>
```

## roll search rules get

A ruleset's rules.

```text
roll search rules get [OPTIONS] <CLUSTER> <RULESET>
```

## roll search rules put

Create or replace a ruleset (`{"rules": […]}` or an array of rules; inline, `@file` or `-`).

```text
roll search rules put [OPTIONS] <CLUSTER> <RULESET> <BODY>
```

## roll search rules delete

Delete a ruleset.

```text
roll search rules delete [OPTIONS] <CLUSTER> <RULESET>
```

## roll search rules test

Which of the ruleset's rules match these criteria (`key=value`, e.g. `query_string=shoes`).

```text
roll search rules test [OPTIONS] <CLUSTER> <RULESET> <CRITERIA>...
```

## roll search judgments list

The cluster's judgment lists: source, queries, ratings, when built.

```text
roll search judgments list [OPTIONS] <CLUSTER>
```

## roll search judgments get

A list's judged queries, as `index evaluate --judgments` takes them.

```text
roll search judgments get [OPTIONS] <CLUSTER> <NAME>
```

## roll search judgments put

Make or replace a list from JSON or CSV (`query,_id,rating`, as `index evaluate --judgments` reads), inline, `@file` or `-`.

```text
roll search judgments put [OPTIONS] <CLUSTER> <NAME> <JUDGMENTS>
```

- `--source <SOURCE>`: `manual` (the default) or `import`

## roll search judgments from-clicks

Make or replace a list from an index's click analytics: clicks over expected clicks at each position (COEC), for queries searched at least --min-searches times.

```text
roll search judgments from-clicks [OPTIONS] --index <INDEX> <CLUSTER> <NAME>
```

- `--index <INDEX>`: The index whose analytics (`index.roll.analytics.enabled`, `search_click` events) rate its documents
- `--min-searches <MIN_SEARCHES>`: Searches a query needs in the window (default 10)
- `--max-rank <MAX_RANK>`: Positions counted, 1 to 20 (default 20)
- `--days <DAYS>`: Days of analytics read, 1 to 30 (default 30)

## roll search judgments delete

Delete a list and its index.

```text
roll search judgments delete [OPTIONS] <CLUSTER> <NAME>
```

## roll search explain

Why a document matches a query (or doesn't), and how its score is made.

```text
roll search explain [OPTIONS] <CLUSTER> <INDEX> <ID> [BODY]
```

- `[BODY]`: `{"query": …}`, inline, `@file` or `-`
- `--q <Q>`: Lucene query string instead of a body (`title:shoes`)

## roll search docs get

```text
roll search docs get [OPTIONS] <CLUSTER> <INDEX> <ID>
```

## roll search docs put

Create or replace a document.

```text
roll search docs put [OPTIONS] <CLUSTER> <INDEX> <ID> <BODY>
```

- `--refresh`

## roll search docs add

Index a document under a new id.

```text
roll search docs add [OPTIONS] <CLUSTER> <INDEX> <BODY>
```

- `--refresh`

## roll search docs delete

```text
roll search docs delete [OPTIONS] <CLUSTER> <INDEX> <ID>
```

- `--refresh`

## roll search usage

Usage and roll's cost estimate summed over every cluster you reach, each cluster's own, its month so far and its spend cap.

```text
roll search usage [OPTIONS]
```

- `--days <DAYS>`: [default: 30]

## roll search keys list

The cluster's active keys (wakes it).

```text
roll search keys list [OPTIONS] <CLUSTER>
```

## roll search keys create

A new key, printed once, for `Authorization: ApiKey <key>`.

```text
roll search keys create [OPTIONS] <CLUSTER> <NAME>
```

- `--access <ACCESS>`: `data`: indices, templates, pipelines and lifecycle policies, no security (users, roles, keys); `read`: search and read the indices only; `append`: add documents to the named data streams only (a log drain; it can't read them); `otel`: an OpenTelemetry Collector's key for the cluster's OTLP intake (OTel's own data streams, write only); `admin`: everything the cluster's own user may do [default: data]
- `--read-only`: Shorthand for `--access read`
- `--indices <INDICES>`: Index names or patterns the key reaches (comma-separated or repeated; default every index). Not with `admin`
- `--expires-in <EXPIRES_IN>`: Stop working after this long (90s, 15m, 1h, 30d)

## roll search keys revoke

Revoke a key: clients using it fail at once.

```text
roll search keys revoke [OPTIONS] <CLUSTER> <ID>
```

## roll search inference list

The cluster's endpoints (wakes it).

```text
roll search inference list [OPTIONS] <CLUSTER>
```

## roll search inference create

A new endpoint.

```text
roll search inference create [OPTIONS] --model <MODEL> <CLUSTER> <ID>
```

- `--service <SERVICE>`: openai (or any OpenAI-compatible server with --url), cohere or anthropic [default: openai]
- `--task <TASK>`: text_embedding, sparse_embedding, rerank, completion or chat_completion [default: text_embedding]
- `--model <MODEL>`: The provider's model id, e.g. text-embedding-3-small
- `--url <URL>`: An OpenAI-compatible endpoint URL (vLLM, Ollama, LiteLLM; public addresses only)
- `--dimensions <DIMENSIONS>`: Embedding dimensions (openai text_embedding)
- `--max-tokens <MAX_TOKENS>`: Completion length (anthropic requires it)
- `--api-key-env <API_KEY_ENV>`: The environment variable holding the API key
- `--api-key-stdin`: Read the API key from stdin instead
- `--secret <SECRET>`: The key from a roll secret: its name (in --environment, at the folder's root) or a reference, `roll://ENV[/folder]/KEY` (`roll://PROJECT@ENV/KEY` when the cluster is on several projects' canvases).
- `--environment <ENVIRONMENT>`: The environment of --secret's name [default: production]

## roll search inference test

Run an endpoint on some text (a rerank endpoint ranks the --doc texts against it).

```text
roll search inference test [OPTIONS] <CLUSTER> <ID> <TEXT>
```

- `--doc <DOCS>`: A document to rank (rerank endpoints); repeat for several

## roll search inference delete

Delete an endpoint: semantic_text fields using it can't embed new text.

```text
roll search inference delete [OPTIONS] <CLUSTER> <ID>
```

## roll search chat

Answers with citations from a chat profile: `roll search chat <cluster> <profile> "question"`, or `roll search chat profiles list|create|delete`.

```text
roll search chat [OPTIONS] [CLUSTER] [PROFILE] [QUESTION]
```

- `[CLUSTER]`: The cluster
- `[PROFILE]`: The chat profile
- `[QUESTION]`: The question
- `--param <PARAMS>`: Search application params, as `key=value` (a profile over a search application)

## roll search chat profiles list

Every profile of the cluster.

```text
roll search chat profiles list [OPTIONS] <CLUSTER>
```

## roll search chat profiles create

A profile that answers from an index (`--index`: roll searches its text and `semantic_text` fields) or a search application (`--application`: its template), with a `completion` or `chat_completion` endpoint.

```text
roll search chat profiles create [OPTIONS] --inference-id <INFERENCE_ID> <CLUSTER> <NAME>
```

- `--index <INDEX>`
- `--application <APPLICATION>`
- `--inference-id <INFERENCE_ID>`: The completion endpoint (`roll search inference create … --task chat_completion`)
- `--instructions <INSTRUCTIONS>`: What the model is told besides roll's rules (tone, product, language)
- `--field <FIELDS>`: `_source` fields shown with each source (title, url); repeat for several
- `--passage <PASSAGES>`: Fields whose passages the model reads (default: what the query searches)
- `--max-sources <MAX_SOURCES>`
- `--max-output-tokens <MAX_OUTPUT_TOKENS>`
- `--max-tokens-per-day <MAX_TOKENS_PER_DAY>`

## roll search chat profiles delete

Delete a profile.

```text
roll search chat profiles delete [OPTIONS] <CLUSTER> <NAME>
```

## roll search crawler import

Make or update a crawler from an Elastic Open Crawler YAML config (`crawler.yml`): domains, seed and sitemap URLs, crawl rules and limits; a domain's `auth` goes in the connector's sealed fields. Lists every key it drops.

```text
roll search crawler import [OPTIONS] <CLUSTER> <FILE>
```

- `<FILE>`: The Open Crawler config file
- `--connector <CONNECTOR>`: The connector's id (default: from `output_index`)
- `--preset <PRESET>`: `docs`: one record per section of a documentation site (lvl0 to lvl6, content, the URL with its #anchor), as DocSearch makes them

## roll search crawler create

Crawl a site from one URL: makes a crawler for it (`content-<connector>`) and starts its first full crawl. Test the URL first with `roll search crawler test`.

```text
roll search crawler create [OPTIONS] <CLUSTER> <URL>
```

- `--connector <CONNECTOR>`: The connector's id (default: from the URL's host)
- `--preset <PRESET>`: `docs`: one record per section of a documentation site, as DocSearch makes them

## roll search crawler test

Test one URL through the crawler's path, writing nothing: robots.txt and the rule that decides it, the redirects, what would be indexed and which links would be queued.

```text
roll search crawler test [OPTIONS] <CLUSTER> <URL>
```

- `--connector <CONNECTOR>`: Use this `roll_web_crawler` connector's configuration (default: a crawl of the URL's site)

## roll search crawler verify

Verify a site for the crawler's higher limits: a domain by a DNS TXT record (every origin on it), or a URL's origin by the file that origin serves (that origin alone). Prints what to publish; `--check` then checks it.

```text
roll search crawler verify [OPTIONS] <CLUSTER> <DOMAIN>
```

- `<DOMAIN>`: A domain (`example.com`), or a URL (`https://docs.example.com`) for one origin
- `--check`: Check for the token now, instead of starting

## roll search crawler sites

The domains and origins the cluster verified, or started verifying.

```text
roll search crawler sites [OPTIONS] <CLUSTER>
```

## roll search migrate

Copy indices from Elasticsearch, OpenSearch, Algolia, Typesense or Meilisearch into a cluster: without --index, list the source's indices; --dry-run shows what each becomes and what didn't map; otherwise start the copies (roll's tasks), --wait to follow them.

```text
roll search migrate [OPTIONS] <CLUSTER>
```

- `--from <FROM>`: elasticsearch, opensearch, algolia, typesense or meilisearch [default: elasticsearch]
- `--host <HOST>`: The source's URL (not Algolia's)
- `--app-id <APP_ID>`: Algolia's application id
- `--username <USERNAME>`: Elasticsearch or OpenSearch: sign in as this user (the password in ELASTICSEARCH_PASSWORD)
- `--api-key-env <API_KEY_ENV>`: The environment variable holding the source's key
- `--api-key-stdin`: Read the source's key from stdin instead
- `--index <INDICES>`: An index to copy, `name` or `name=copy-name`; repeat for several
- `--dry-run`: Show what each index becomes (mappings, synonyms, rules, what didn't map); make nothing
- `--size <SIZE>`: Documents per page read from the source
- `--requests-per-second <REQUESTS_PER_SECOND>`: Documents per second per copy (unthrottled unless set)
- `--wait`: Follow the copies until they end
- `--full`: Copy a stopped copy again from the start instead of resuming it
- `--catch-up`: After the copy: read again what changed at the source since it (or the last catch-up) started, writing only what differs
- `--since-attribute <SINCE_ATTRIBUTE>`: With --catch-up: a numeric attribute the records set when they change (only those changed since are read; without it every record is read and compared)
- `--since-unit <SINCE_UNIT>`: --since-attribute's unit: s (the default) or ms
- `--cutover`: Move an alias to each copy in one step (the source's index name unless --alias); no key is needed
- `--alias <ALIAS>`: With --cutover: the alias to move

## roll search browser-keys create

A key a web page can ship: read-only, on one search application (it can then only run that application's search) or on named indices, rate limited. Printed once.

```text
roll search browser-keys create [OPTIONS] <CLUSTER> <NAME>
```

- `--application <APPLICATION>`: The search application it may search (`<index>-search` for an app preset index)
- `--indices <INDICES>`: Or the indices it may read
- `--expires-in <EXPIRES_IN>`: Stop working after this long (1h, 30d)
- `--per-minute <PER_MINUTE>`: Its requests per minute from all pages together (default 600)
- `--per-ip-per-minute <PER_IP_PER_MINUTE>`: Its requests per minute from one visitor's address (default 60: search as you type sends one a keystroke, and an office shares one address)

## roll search browser-keys usage

A browser key's requests, 429s by reason and other refusals over time, with a derived key's top users and the top refused origins.

```text
roll search browser-keys usage [OPTIONS] <CLUSTER> <KEY>
```

- `<KEY>`: The browser key's id
- `--window <WINDOW>`: 1h, 24h or 14d [default: 24h]

## roll search browser-keys derive

A key derived from a derivable browser key and signed here with its signing secret (`ROLL_SEARCH_SIGNING_SECRET`, never an argument), printed for `Authorization: ApiKey <key>`. It only narrows its parent; the cluster refuses one that would widen it.

```text
roll search browser-keys derive [OPTIONS] <CLUSTER> <KEY>
```

- `<CLUSTER>`: The cluster's name
- `<KEY>`: The parent browser key's id
- `--expires-in <EXPIRES_IN>`: Stop working after this long (90s, 15m, 1h; 24h at most) [default: 1h]
- `--indices <INDICES>`: Some of the parent's indices (names or patterns within its own)
- `--filter <FILTER>`: A query (JSON) ANDed with the parent's filter, e.g. '{"term":{"tenant":"acme"}}'
- `--user <USER>`: The end customer it's for: its own share of the parent's rate limit
- `--origins <ORIGINS>`: Pages it may be sent from (some of the cluster's allowed origins)
- `--per-minute <PER_MINUTE>`: Its user's requests per minute, below the user's share (needs --user)

## roll search alerts list

The cluster's rules and their state (`ok` or `firing`).

```text
roll search alerts list [OPTIONS] <CLUSTER>
```

## roll search alerts create

Adds a rule, e.g. `--metric p99_ms --op '>' --threshold 500 --window 5m --webhook URL`. A webhook's signing secret comes from `ROLL_SEARCH_ALERT_SECRET` (never an argument), else one is made here and printed once: give it to the receiver.

```text
roll search alerts create [OPTIONS] --metric <METRIC> --op <OP> --threshold <THRESHOLD> <CLUSTER>
```

- `--metric <METRIC>`: p99_ms, p95_ms, error_rate (5xx, % of requests), throttle_rate (429s, %), request_rate (a second), month_cost_usd, or spend_cap_pct (this month's cost as a % of the cluster's spend cap: rules at 50, 80 and 100 warn before and when it stops)
- `--op <OP>`: >, >=, < or <=
- `--threshold <THRESHOLD>`
- `--window <WINDOW>`: Whole minutes from 1m to 24h (none for month_cost_usd and spend_cap_pct)
- `--name <NAME>`
- `--webhook <WEBHOOK>`: A URL to POST signed changes to (repeatable)
- `--slack <SLACK>`: `<install>/<channel>`: a channel of one of your roll code Slack installs (repeatable)
- `--discord <DISCORD>`: `<install>/<channel>`: a channel of one of your roll code Discord installs (repeatable)

## roll search alerts delete

```text
roll search alerts delete [OPTIONS] <CLUSTER> <RULE>
```

## roll search alerts test

Sends a test delivery to each of the rule's targets.

```text
roll search alerts test [OPTIONS] <CLUSTER> <RULE>
```

## roll search alerts deliveries

The rule's newest deliveries: what was sent, to which target, and how it went.

```text
roll search alerts deliveries [OPTIONS] <CLUSTER> <RULE>
```

## roll search export get

Every target: its status, its collector, its headers' names and each stream's state.

```text
roll search export get [OPTIONS] <CLUSTER>
```

- `--target <TARGET>`: Only this target (with --json, only its object; null without it)

## roll search export set

Sets a target, or changes it (each stream keeps its place). A cluster has at most 4 targets, each to its own collector. Header values are read from a file, never from the command line: `--header-file collector.headers`, one `Name: value` a line (`-` reads them from stdin).

```text
roll search export set [OPTIONS] --url <URL> <CLUSTER>
```

- `--target <TARGET>`: The target's name (a-z, 0-9 and -; default `default`)
- `--url <URL>`: The collector's base URL, as you'd give OTEL_EXPORTER_OTLP_ENDPOINT (an https URL on a public address; roll adds /v1/metrics and /v1/logs); with --exact, one signal's URL
- `--exact`: Use --url as is, as OTEL_EXPORTER_OTLP_{METRICS,LOGS}_ENDPOINT would (an intake whose paths aren't OTLP's own): the streams are then metrics alone, or slowlog and/or audit. Left out on a change, the target keeps what it has
- `--no-exact`: Add /v1/metrics and /v1/logs to --url again (undoes --exact)
- `--streams <STREAMS>`: metrics, slowlog and/or audit, comma separated (a new target: all three; left out on a change, the target keeps its own)
- `--encoding <ENCODING>`: How batches are written: json (OTLP/HTTP JSON) or protobuf (OTLP/HTTP protobuf, as OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf: for an intake that takes only that, such as Datadog's logs intake).
- `--header-file <HEADER_FILE>`: The collector's headers (its key), one `Name: value` a line; `-` reads stdin. They replace every header the export has. Left out, the ones it has stay, on the same collector only: another scheme, host or port needs its headers again
- `--no-headers`: Send no headers (replaces the ones it has)

## roll search export test

Sends one test record to a target's collector and waits (up to 30 s) for its answer; fails when the collector refuses it.

```text
roll search export test [OPTIONS] <CLUSTER>
```

- `--target <TARGET>`: The target's name (default `default`)

## roll search export skip

Moves a target's stream (metrics, slowlog or audit) past the batch its collector refuses: the collector never gets those records. What came after it is sent as usual.

```text
roll search export skip [OPTIONS] <CLUSTER> <STREAM>
```

- `--target <TARGET>`: The target's name (default `default`)

## roll search export delete

Stops a target; each of its streams' places goes with it.

```text
roll search export delete [OPTIONS] <CLUSTER>
```

- `--target <TARGET>`: The target's name (default `default`)
