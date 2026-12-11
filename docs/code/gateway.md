# roll gateway

roll's model gateway runs on one of the owner's machines: a computer of theirs, or a small sandbox
rented for it in one click ("One click"). The owner's other machines and sandboxes send their coding
agents' model requests to it, and it sends them on to the owner's own upstreams. Orgs and people
alike have one.
Code: `crates/model-gateway` (the gateway), `agent-host/src/gateway.rs` (the daemon that runs it),
`code-control/src/agents/gateway.rs` (the owner's plan on the relay), and
`apps/dashboard/src/components/agents/gateway/` (the UI). Wire: `agent-proto/src/gateway.rs`.

It does what CLIProxyAPI does for API keys and compatible upstreams, in Rust and inside roll:

- **Inbound APIs.** It speaks the three APIs coding agents use: Anthropic Messages (Claude Code),
  OpenAI Responses (Codex) and OpenAI Chat Completions (most ACP agents).
- **Upstreams.** It sends requests to Anthropic, OpenAI, Azure OpenAI, Amazon Bedrock, Google Vertex
  AI, OpenRouter, or any Anthropic- or OpenAI-compatible base URL.
- **Translation.** Where an upstream speaks another API, it translates the request, the response and
  the stream.
- **Routing.**
  - Aliases and per-model routes.
  - Priority order, and failover between upstreams on errors and outages.
  - Circuit breaking and session affinity.
- **Client keys.** Each machine gets its own key, which can be revoked.
- **Records.**
  - Usage and cost history by machine, project, thread, model and upstream.
  - A request log.

## Limits

These are the user's and roll's rules, not settings:

- **No consumer subscriptions.** The gateway never stores, proxies or rotates consumer-subscription
  logins (Claude.ai or ChatGPT sign-ins). Upstreams take API keys and cloud credentials only.
  - Anthropic's Usage Policy prohibits services that "route requests through consumer
    subscriptions".
  - Claude Code's legal page says developers "may not collect, store, or intermediate Claude.ai
    credentials".
  - A machine whose agents should use a subscription logs that agent in on that machine itself
    ("Logging providers in", agents.md).
- **No disguised clients.** Requests go out as `roll-gateway/<version>`, followed by the client's
  own user agent. The gateway never presents a request as Claude Code or Codex, the "cloaking"
  CLIProxyAPI does by default.
- **No working around rate limits.** A 429 cools that upstream down for its `retry-after`, and only
  an upstream of another provider may take over. The gateway never tries another key of the same
  provider to get around that provider's limits (OpenAI's Terms: no circumventing rate limits).
  Failover between providers the owner pays for, on errors and outages, is what LiteLLM and
  OpenRouter do.
- **No management API.** The gateway has no management HTTP API. It is managed through daemon
  commands over the relay, and none of them returns a key, so no route exists to download one.

## Where it runs

The owner picks a machine, under "Set up the gateway on this computer", or "Set up model access"
rents a sandbox for it ("One click"). That machine's `roll agent up` runs the gateway in-process as
a supervised task, so there is nothing else to install. A sandbox can run it like any computer: its
members reach it through roll's relay ("Reachability"). A machine without the daemon can run it
alone with `roll gateway serve --config gateway.toml` ("Standalone").

- **Listening.**
  - It always listens on the loopback addresses.
  - It also listens on the addresses the owner names (`GatewaySettings.listen`, IP literals, never
    an unspecified address), all on one port (`port`, 8790).
  - When a bind fails, the daemon reports `GatewayRun::Failed` with the reason, keeps serving the
    addresses it did bind, and retries with backoff.
- **Live changes.** Changing upstreams, routes or keys applies from the next request. Listeners are
  rebound only when the addresses or the port change, so a change never drops a request in flight.
- **Storage.** `gateway.db`, mode 0600, in the daemon's data directory, holds:
  - client keys, as SHA-256 hashes;
  - hourly usage roll-ups, kept `retention_days` (400);
  - the request log, kept 7 days and at most 100,000 rows;
  - bodies, kept a day and only while `log_bodies` is on.

  Settings and upstream keys are in `agent.db`, next to the endpoints' keys.

## One click

One click is the only way to set the gateway up: a machine whose providers need a login is offered
it before a sign-in (the card's "nothing can run yet" state), and so are the canvas's "+ Add"
(Model access; its settings once there's a gateway), the owner's Gateway settings ("Set up model
access", and "Set up again" where it was), machine settings › Gateway ("Model access on this
computer": the same steps on that machine) and the top of machine settings › Endpoints. There's
no separate setup wizard: API keys, routes and addresses are the gateway's settings afterwards. Signing in on that machine alone stays, as a quiet link ("Sign in on this
machine only"); every other endpoint is behind "Custom endpoint" there.

- **No gateway yet: "Set up model access".** One press runs every step, each said as it happens
  (`lib/model-access.ts`, `setUpModelAccess`):
  1. Rent the owner's smallest sandbox size, named `model-access` (the secondary option, "Run it on
     <machine> instead", skips this and uses that machine).
  2. Wait for its daemon's `hello` (its seal key), up to five minutes.
  3. Start the gateway there (`gateway.configure`, enabled on the default port).
  4. Save the plan with `new_sandboxes` on. The button's line ("roll rents a small sandbox for it,
     billed to you. Your machines' AI requests go out from it.") and the dialog's notice are THE
     NOTICE, so pressing it is the acknowledgement (`acknowledged_at`).
  5. Join every machine of the owner, the host first. One that's offline, has no provider, or keeps
     its providers on another endpoint is skipped and said why; one whose join fails says so, and
     the rest go on.
  6. The sign-in: what the host reports (`GatewayInfo.signins`): a subscription's device code, or a
     browser sign-in whose pasted address is sealed in the browser to the host
     (`roll-gateway-signin:<id>`) before it's sent. A host that reports none takes an API key
     (Anthropic or OpenAI), sealed to the host the same way (`roll-gateway-upstream:<id>`). The
     field is emptied before anything is sent. Nothing is shown as signed in that the host didn't
     report.
- **A gateway already: "Use roll gateway on <machine>".** It joins that one machine.
- **A new sandbox** joins on its first `hello` while `new_sandboxes` is on, so its card says it's
  joining instead of asking for a sign-in.
- **The gateway's card** on the canvas lists the host's accounts (or its API keys) and has
  "Add account", the same sign-in step.

## THE NOTICE

When a machine uses the gateway, every AI request from it goes out from the gateway's computer:
from its network and its IP address. The providers see that computer, not the machine the agent
runs on.

roll says so plainly, with the gateway computer's name, everywhere the gateway is chosen or used:

- in setup, which the owner acknowledges (`GatewayPlan.acknowledged_at`);
- in the Gateway section's list of machines;
- in a member's machine settings (its endpoint and its providers' rows);
- in the new-sandbox dialog when new sandboxes join;
- beside "Set up model access" and in its dialog, and beside "Use roll gateway on <machine>"
  ("One click");
- in a provider's status ("via roll gateway on <computer>").

The notice also says what happens when that computer is offline:

- Requests from the members fail.
- If the owner turned on fallback (`GatewayPlan.fallback`), a member's providers start on their own
  logins or keys instead.

The dashboard's `GatewayNotice` is the one component that says it.

## Machines that use it

A member machine has an ordinary endpoint (agents.md, "Endpoints"):

| Field | Value |
|---|---|
| `id` | `roll-gateway` |
| `kind` | `gateway` |
| `name` | "roll gateway on <computer>" |
| URL | the URL it reaches the gateway by |
| key | a client key of its own |

- **Variables.**
  - Claude Code gets `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN`.
  - Codex gets a roll model provider at `<base>/v1` (Responses).
  - Other agents get `OPENAI_BASE_URL` (`<base>/v1`) and `OPENAI_API_KEY`, plus the Anthropic
    variables.
- **Joining** (`POST /v1/code/agents/{owner}/gateway/members`):
  1. The relay asks the gateway's daemon for a client key, with `gateway.client.issue` and the
     member's `seal_key`.
  2. The gateway mints the key (`rgk_…`), keeps only its hash, and answers the key sealed to the
     member with the endpoint's associated data (`roll-endpoint:roll-gateway`).
  3. The relay passes that box on unchanged in `endpoint.set`.

  The relay and the browser never see a client key. Revoking it (leaving, or "Revoke" in the
  gateway's clients) refuses the member's next request.
- **Attribution.** For usage by thread and project, the member's daemon adds `x-roll-thread` and
  `x-roll-project` headers (ids only):
  - Claude Code through `ANTHROPIC_CUSTOM_HEADERS`;
  - Codex through its model provider's `env_http_headers` (a fixed `-c` override naming
    `ROLL_GATEWAY_THREAD` and `ROLL_GATEWAY_PROJECT`, which each session's process gets).

  Only where the process is the thread's own. The gateway reads them and never forwards them.
- **Fallback.** With `fallback` on, the member's daemon checks `<base>/health` (2 s, cached 30 s)
  before starting a provider's process. If the gateway doesn't answer, the provider starts without
  the endpoint, on its own login or keys, and its status says so. A running session keeps what it
  started with.
- **New sandboxes.** With `new_sandboxes` on, a sandbox joins when its daemon first says hello. The
  relay spawns the join on the node holding the owner's agents lease. A sandbox roll hosts elsewhere
  (a backend other than `docker`) joins through a relay-forwarded port ("Reachability").
- **Providers on another endpoint.** A provider uses one endpoint on a machine, so joining with it
  takes it from the endpoint it uses (a CLIProxyAPI, say). Setting up joins a machine without them
  (`GatewayJoin.providers`, `joinProviders`); connecting it on the canvas lists them to tick; a
  machine whose every provider stays where it is doesn't join. The daemon remembers which endpoint each provider
  came from (`Stored.taken`): leaving (or removing the gateway) puts it back there, if that endpoint
  is still on the machine and nothing else took the provider since.

## Reachability

Machines connect out to roll, and roll never opens a port on them to the outside (agents.md).
Members reach the gateway over a network the owner already has, or through roll:

1. **The same computer**: a loopback URL (`http://` + loopback + `:8790`).
2. **The owner's network**: a LAN or tailnet address of the gateway's computer. The owner adds it
   as a listen address and as a labelled URL in the plan ("Tailscale", "Office LAN").
3. **Local Docker sandboxes** (the `docker` backend on the gateway's computer): the
   `roll-sandboxes` bridge's gateway address, as a listen address and a URL ("Docker sandboxes").
   Sandboxes can't reach each other (`enable_icc=false`), but they reach the host's bridge address
   unless the operator's firewall drops it (agents.md, "Sandboxes"). In that case, allow the
   gateway's port first.

4. **Through roll: a relay-forwarded port.** Where no network does, the relay carries the bytes,
   as it does for the org's pool (docs/code/bots.md §6.3, "the relay-forwarded port"; the same
   frames, windows and limits). It does this for a hosted sandbox (no route to the owner's
   network), for every machine of a gateway on a sandbox (nothing reaches into a sandbox), and for
   a join with no URL to a plan that has none. The relay decides it at the join
   (`GatewayMember.relay`); the owner picks no address.
   - **The member's end.** `forward.listen {forward: "roll-gateway", target: "gateway", endpoint:
     "roll-gateway"}` (relay only) has the member's daemon listen on `127.0.0.1`, and the
     `roll-gateway` endpoint's base URL is that port. The relay records the member, with its
     client and `relay`, before it sets the endpoint, so the endpoint's first model check can
     already open a stream.
   - **The relay** checks each `open {target: "gateway"}` against what's stored now: the owner
     has a plan; its host is another machine of the same owner that hasn't been revoked; and the
     opener is a member holding a client key that joined through roll. The gateway's own machine
     uses loopback. Anything else is a `close` with the reason. It never parses, keeps or logs a
     payload. An asleep sandbox host is woken and the stream waits for its link. Leaving closes
     the member's forward and its streams; removing the plan closes every stream to it.
   - **The host's end** never dials an address it was sent: an `open` goes to the gateway's own
     loopback listener on its port, only while it's serving there. The gateway checks the
     member's client key on every request, as it does for any member. It has no management HTTP
     API to reach.

   Every token of such a member's requests goes through roll's relay, in frames it doesn't read.

## Routing

For a request asking for model `m`:

1. **Candidates.**
   - **Route**: the most specific route for `m` (exact, then the longest prefix ending in `*`) gives
     its targets in order, each an upstream and the model name to ask it for. An alias is a route
     that renames the model.
   - **No route**: every enabled upstream that serves `m` (its `models` patterns, or what its
     `/models` listed), in the settings' order (priority).
2. **Health.**
   - An open circuit skips the upstream until it half-opens: 5 failures in a row open it for 30 s,
     doubling up to 5 minutes; one request then tries it, and a success closes it.
   - A cooling upstream is skipped until its 429's `retry-after` (at most 10 minutes).
3. **Affinity** (`affinity`, on by default). A session goes back to the upstream it started on
   while that one is healthy, so prompt caches keep hitting.
   - Session ids come from Claude Code's and Codex's session headers, then `prompt_cache_key` or
     `metadata.user_id`.
   - At most 10,000 sessions are remembered, each for an hour.
4. **Failover.**
   - A connection error, a timeout, a 5xx, Anthropic's 529, a 401 or 403 (the owner's key is
     wrong) or an error event before a stream's first event moves to the next candidate, but only
     before the first byte reaches the client. A 404 moves on too, without counting against the
     circuit.
   - A 429 moves only to an upstream of another provider, and while it cools down every upstream
     of its provider is skipped. The named kinds are one provider each, whatever their host or
     key (two Anthropic keys, two Azure resources, two Bedrock regions); a compatible upstream is
     the provider at its host; two upstreams at one host are one provider.
   - Every upstream tried is in the log entry's `attempts`.

**Which API goes upstream:**

- the client's own API when the upstream speaks it (passed through: only the model name changes,
  and streams are byte-exact);
- else Messages for the Anthropic family;
- else Responses for an OpenAI-family upstream when the client sent Responses;
- else Chat.

## Upstreams

| Kind | URL | Auth | Speaks |
|---|---|---|---|
| `anthropic` | `https://api.anthropic.com` | `x-api-key` | Messages |
| `openai` | `https://api.openai.com/v1` | bearer | Chat, Responses |
| `azure_openai` | `<base>/openai/v1` | `api-key` | Chat, Responses |
| `bedrock` | `bedrock-runtime.<region>.amazonaws.com` | a Bedrock API key, or SigV4 from `ACCESS_KEY_ID:SECRET_ACCESS_KEY` | Messages (InvokeModel; its event stream decoded) |
| `vertex` | `<region>-aiplatform.googleapis.com` in `project` | a service account's JSON (a token from its JWT, cached) | Messages for Claude (`rawPredict`), Chat for other models |
| `openrouter` | `https://openrouter.ai/api/v1` | bearer | Chat |
| `anthropic_compatible` | `<base>/v1/messages` | `x-api-key` and bearer | Messages |
| `openai_compatible` | `<base>/chat/completions` (and `/responses` with `responses`) | bearer | Chat (Responses) |

- **Keys.** A key is sealed to the gateway's daemon in the browser (`roll-seal-v1`, associated data
  `roll-gateway-upstream:<id>`), or read from 1Password on that computer (`key_ref`).
- **Keys from roll secrets.** `key_ref` may instead be a roll secrets reference
  (`roll://ENV[/folder]/KEY`), exactly as `roll_secrets::Reference::parse` (from
  `roll-secrets-ref`) reads it in `UpstreamSpec::check`. The daemon never reads it itself; it works
  as an agents endpoint's `roll://` key does (docs/code/agents.md, "Endpoints";
  `code-control/src/agents/endpoint_refs.rs`).
  - **Bound on `gateway.configure`.** The relay has roll secrets bind every such upstream's
    reference to the command's sender (`Secrets::bind_ref`). The reader is the host machine,
    `agent:<machine name>` in reach and the audit log, the same reader as its endpoints. The maker is
    kept in `agent_endpoint_refs` under `upstream:<id>`, which only the relay writes. A sender roll
    secrets refuses gets the 403, and nothing reaches the host. `gateway.remove` drops them.
  - **Sent sealed.** After each `hello` and once a minute, the relay reads each one as its maker may
    now (`digest_as`, then `resolve_as` when it moved). It sends the value sealed to the daemon's
    `seal_key` with `roll-gateway-upstream-ref:<id>`, so it never opens as a browser-sealed key.
    The command is `gateway.upstream_key {upstream, key: {type: set, sealed}}`, from `roll`. The
    relay keeps no copy, and the daemon holds it in memory only. Until it arrives, the upstream has
    no key.
  - **Failing closed.** When the maker can no longer reveal it, the relay sends
    `{type: refused, reason}`. The upstream then gets no key (`Gateway::refuse_keys`), and a
    request doesn't go on to another upstream of the same provider (`route::same_provider`, as
    after a 429): another key of that provider is never the way around a key that was taken away.
    Upstreams of other providers still take over. `gateway.status` shows the reason as the
    upstream's `last_error`, and the request fails with 502. Only a refusal is sent as one: when
    roll secrets can't answer (starting, a database failover), the host keeps the key it holds
    (docs/code/agents.md, "Endpoints").
  - **Relay only.** The relay refuses a `gateway.upstream_key` sent to `…/commands` (403).
- **Private addresses.** Private, loopback and tailnet addresses are refused, whether written out or
  resolved, unless the upstream allows them (`allow_private`, for a model server on the owner's
  network). The client follows no redirects.
- **Testing** (`gateway.test`). Asks each upstream for its model list (Bedrock: its foundation
  models; Vertex: a token). It never generates.

## Standalone

A computer without `roll agent up` runs the same gateway from a TOML file:

```toml
# gateway.toml
port = 8790
listen = ["100.101.102.103"]   # besides loopback: this computer's tailnet or LAN address
# data_dir = "/var/lib/roll-gateway"   # where gateway.db lives (default: this file's directory)

[[upstreams]]
id = "anthropic"
name = "Anthropic"
kind = "anthropic"

[[upstreams]]
id = "openai"
name = "OpenAI"
kind = "openai"

[[routes]]
model = "fast"
targets = [{ upstream = "anthropic", model = "claude-haiku-4-5" }]

[keys]                          # never a key itself: an environment variable or a file
anthropic = "env:ANTHROPIC_API_KEY"
openai = "file:/etc/roll/openai.key"
```

The file is `GatewaySettings` (above) in TOML, plus `[keys]` and `data_dir`; relative paths are
from the file's directory. Unlike the daemon's settings, `enabled` defaults to on.

1. `roll gateway serve --config gateway.toml` serves it until Ctrl-C, and applies the file again
   when it's saved (a file that doesn't parse or check is reported, and the settings in use stay).
   A key file is read when the config is: after rotating one, touch the config.
2. `roll gateway client add <name> --config gateway.toml` makes a client key and prints it once,
   with the variables a client uses. `client list` and `client revoke <id>` manage them, with or
   without a running `serve`; a revoked key is refused on its next request.
3. A client points at the gateway:
   - Claude Code and Anthropic SDKs: `ANTHROPIC_BASE_URL=http://<address>:8790` and
     `ANTHROPIC_AUTH_TOKEN=<key>`;
   - Codex and OpenAI SDKs: `OPENAI_BASE_URL=http://<address>:8790/v1` and `OPENAI_API_KEY=<key>`.

## Inbound

| Route | API |
|---|---|
| `POST /v1/messages` | Anthropic Messages |
| `POST /v1/messages/count_tokens` | Anthropic token counting (passed to an Anthropic-family upstream, else estimated) |
| `POST /v1/chat/completions` | OpenAI Chat |
| `POST /v1/responses` | OpenAI Responses |
| `GET /v1/models` | every model the gateway offers, in OpenAI's shape with Anthropic's fields |
| `GET /health` | `{"ok": true}`, with no key |

- **Client keys.** A client key comes as `Authorization: Bearer`, `x-api-key` or `api-key`, and is
  looked up on every request.
- **Errors.** Errors come back in the client's API's shape.
- **Limits.**

  | What | Limit |
  |---|---|
  | Request body | 32 MiB |
  | Non-streamed upstream body | 32 MiB |
  | Streamed event | 8 MiB |
  | Gap between upstream chunks | 5 minutes |
  | Requests in flight | 256 |

## Usage and cost

Every finished request adds to an hourly roll-up for each combination of:

- client (machine), project and thread;
- the model asked for;
- the upstream and its model.

It also adds a log row. `gateway.usage` sums the roll-ups by model, machine, project, thread or
upstream, in hours or days.

Cost is an estimate from list prices (`model-gateway/src/price.rs`, dated) or the owner's
`prices`. It is in micro-dollars, and it is not a bill: the bill is each provider's own.

## Management

These are daemon commands on the gateway's machine, all owner-only. Agent tokens are refused
(`agents/policy.rs`).

| Command | Effect |
|---|---|
| `gateway.configure {settings}` | Replace the settings, apply them live, and send `hello` with `MachineConfig.gateway` |
| `gateway.key {upstream, key}` | Set or clear an upstream's sealed key |
| `gateway.upstream_key {upstream, key}` | An upstream's `roll://` key from roll secrets, sealed, or why it's refused (roll's relay only) |
| `gateway.client.issue {name, machine, seal_key}` | Mint a client key and answer it sealed to `seal_key` (`IssuedClient`) |
| `gateway.client.revoke {client}` | Revoke a client key |
| `gateway.test {upstream?}` | Check one upstream, or all of them |
| `gateway.remove {}` | Stop, and forget settings, keys, clients and history |
| `gateway.status {}` | Health of the gateway and its upstreams (query) |
| `gateway.usage {from, to, by, bucket}` | Usage (query) |
| `gateway.log {after?, before?, limit, errors}` | The request log (query) |
| `gateway.log.body {seq}` | A logged request's bodies (query) |

The owner's plan is on the relay (`GatewayPlan`, docs/code/http-api.md, "Gateway"):

| Route | Effect |
|---|---|
| `GET/PUT/DELETE /v1/code/agents/{owner}/gateway` | Read, set or remove the plan |
| `POST …/gateway/members` | Join a machine |
| `DELETE …/gateway/members/{machine}` | Leave |

Changing the host while machines use it is refused: remove them first.
