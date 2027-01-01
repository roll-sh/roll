# roll gateway

roll's model gateway runs on one of the owner's machines: a computer of theirs, or a small sandbox
rented for it in one click ("One click"). The owner's other machines and sandboxes send their coding
agents' model requests to it, and it sends them on to the owner's own upstreams. Orgs and people
alike have one.
Code: `crates/model-gateway` (the gateway), `agent-host/src/gateway.rs` (the daemon that runs it),
`code-control/src/agents/gateway.rs` (the owner's plan on the relay), and
`apps/dashboard/src/components/agents/gateway/` (the UI). Wire: `agent-proto/src/gateway.rs`.

It does what CLIProxyAPI does for API keys, compatible upstreams and subscription sign-ins, in Rust
and inside roll:

- **Inbound APIs.** It speaks the three APIs coding agents use: Anthropic Messages (Claude Code),
  OpenAI Responses (Codex) and OpenAI Chat Completions (most ACP agents).
- **Upstreams.** It sends requests to Anthropic, OpenAI, Azure OpenAI, Amazon Bedrock, Google Vertex
  AI, OpenRouter, or any Anthropic- or OpenAI-compatible base URL. It also uses the owner's own plan
  sign-ins (Claude, ChatGPT through Codex, GitHub Copilot, Kimi, xAI, Meta, Gemini through a
  Google account's Code Assist, Antigravity and Devin; "Subscriptions").
- **Translation.** Where an upstream speaks another API, it translates the request, the response and
  the stream.
- **Routing.**
  - Aliases and per-model routes.
  - Priority order, and failover between upstreams on errors and outages.
  - Circuit breaking and session affinity.
- **Client keys.** Each machine gets its own key, which can be revoked.
- **A public address.** `https://<owner>-<four letters>.gateway.roll.sh` reaches it from any
  computer, with a key of its own per person or computer ("The public address").
- **Records.**
  - Usage and cost history by machine, key, account, project, thread, model and upstream.
  - A request log.

## Limits

These are the user's and roll's rules:

- **Subscriptions are the owner's call.** The gateway signs the owner's plans in and uses them
  ("Subscriptions"). Several accounts per provider may be pooled and rotated after a 429. The gateway
  adds no gate refusing that: whether a provider's terms allow it for the owner's plan is the
  owner's decision.
  - **Sign-ins stay on the host machine.** They live in its 0600 `gateway.db` (like `agent.db`),
    never in roll's control plane, relay, database, logs, errors or `Debug`. Client keys are
    sealed to each member as before.
  - A machine may still log its agents in on that machine itself ("Logging providers in",
    agents.md).
- **Cloaking, CLIProxyAPI-style (the owner's request).** Subscriptions present a client that isn't
  the provider's own as the provider's own client by default:
  - Claude OAuth requests from non-Claude-Code clients are presented as Claude Code (CLI headers,
    betas, billing/identity system blocks, fake `metadata.user_id`, caller system prompt moved
    out of the top-level slot); Claude Code itself passes through as it came.
  - Codex OAuth requests carry the Codex CLI `User-Agent` and `Originator` unless turned off.
  - Antigravity and Devin go out as the Antigravity IDE and `devin-cli` (`subscription/disguise.rs`).
  - Anthropic API-key upstreams stay caller-owned unless `fingerprint_profile: claude-code-cli`
    or `cloak` is set.
  Every part is customizable per upstream by `UpstreamSpec.cloak` (see "Subscriptions" below) —
  the owner accepted the provider-terms and account risk to match CLIProxyAPI.
- **Credential pools.** A 429 cools only the credential that answered it (an upstream, or a
  subscription account) for its `retry-after`, and the next credential in the owner's order —
  another account, the next upstream, or another API key of the same provider — may take over, as
  CLIProxyAPI pools them. When every eligible credential cools, the client hears the 429 and its
  wait. A refused `roll://` key still bars its provider whole (another key of that provider is
  never used in its place).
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

- **No gateway yet: "Set up model access".** One press runs every step quietly, without a dialog
  (`lib/model-access.ts`, `setUpModelAccess`; `useOneClick` in `components/agents/model-access.tsx`).
  Where it was pressed (and in the canvas toolbar, and on the gateway's card once it's there) one
  line says "Setting up model access…" with the step as a detail; a failure is one line with Try
  again, which waits for the sandbox it rented rather than renting another. Nothing asks for a
  sign-in at the end:
  1. Rent the owner's smallest sandbox size, named `model-access` (the secondary option, "Run it on
     <machine> instead", skips this and uses that machine).
  2. Wait for its daemon's `hello` (its seal key), up to five minutes.
  3. Start the gateway there (`gateway.configure`, enabled on the default port).
  4. Save the plan with `new_sandboxes` on. The button's line ("roll rents a small sandbox for it,
     billed to you. Your machines' AI requests go out from it.", `ONE_CLICK_LINE`, beside every
     place it's offered, the "+ Add" menu's row too) is THE NOTICE, so pressing it is the
     acknowledgement (`acknowledged_at`).
  5. Join every machine of the owner, the host first. One that's offline, has no provider, or keeps
     its providers on another endpoint is skipped and said why; one whose join fails says so, and
     the rest go on.
- **Your accounts, when you want one.** Accounts are the gateway's, which is the owner's: every
  machine on it uses the same ones, and the UI never says they're on a machine or names the host.
  Every provider the gateway signs in to (`MODEL_PROVIDERS`: Claude, ChatGPT, Gemini, GitHub
  Copilot, Grok, Kimi, Meta AI, Antigravity, Devin), each with its mark (`AccountLogo`), is a tile
  in the picker: connected ones first with their accounts and state, then "Subscription" or "API
  key", then "Custom endpoint". A tile opens one chooser (a popover): "Sign in with your <X>
  subscription" first (recommended), then "Use an <Anthropic/OpenAI> API key", then "Custom
  endpoint…" (the owner's endpoint profiles).
  - A subscription: what the host reports (`GatewayInfo.signins`): a device code, or a browser
    sign-in whose pasted address is sealed in the browser to the host
    (`roll-gateway-signin:<id>`) before it's sent. Several accounts of one provider take turns
    (see Subscriptions); "Add another <X> account" goes through the same chooser.
  - An API key: sealed to the host the same way (`roll-gateway-upstream:<id>`). The field is
    emptied before anything is sent.
  - Every provider is always a tile, whatever the host reports. One the host's roll can't sign in
    to (a roll from before sign-ins, or from before that provider; a sandbox keeps the image it was
    made with) says "Needs a gateway update" on its tile, and its subscription row in the chooser
    carries the update instead of a disabled row; its API key and a custom endpoint stay. Nothing
    is shown as signed in that the host didn't report.
  - **Update the gateway.** While the host's roll is behind (`gatewayBehind`), one quiet line at the
    top of Overview and Accounts (and Gateway settings' accounts) says so, once, never on each tile
    (`UpdateGatewayLine`, `components/agents/gateway/manage.tsx`):
    - On a sandbox: "Update the gateway" is Move to › A new sandbox (the current roll), run the same
      quiet way with Stop while the sandbox starts. When the old sandbox has threads, it asks first,
      saying only the gateway moves. From a roll too old to export, the relay moves the settings
      and nothing sealed (see "Moving it"), and the line after counts what to add again ("2 API keys
      need adding again: Anthropic and OpenAI"), or says nothing when nothing was left. Members join
      again as in any move. Then it offers to delete the old sandbox, as Remove does, saying its
      threads go with it.
    - On the person's own machine: "Update roll on <machine>" with the install line, which updates
      roll in place; once it restarts and its `hello` reports `signins`, the tiles unlock by
      themselves.
    - Move to › A new sandbox from a sandbox whose roll is behind is the same update.
    - **A newer roll otherwise.** A gateway's sandbox takes a newer image by itself while it sleeps
      (docs/code/agents.md, "A gateway's sandbox updates itself"). Until then the same place says
      "Update available", and "Update now" updates the sandbox in place after asking, since answers
      under way stop. Accounts, keys and settings are on its disk and stay.
  - They're connected in one place: the popup's Accounts and the Gateway settings ("Your
    accounts", the picker). The gateway's canvas card lists the connected ones ("Claude · 2
    accounts" with Manage), then the others' marks and Connect. A machine offers
    "Connect an account" only when the gateway has no connected providers. The launcher
    checks the provider of the selected model against the same accounts, keys and upstreams
    (`gatewayProviders`, `served`). If it needs access, the picker opens in place. While the
    host is offline its last known accounts can still show, and both prompts stay hidden.
- **A gateway already: "Use roll gateway on <machine>".** It joins that one machine.
- **A new sandbox** joins on its first `hello` while `new_sandboxes` is on, so its card says it's
  joining instead of asking for a sign-in.
- **Sign in on this machine only** stays a quiet link on a machine card's offer: the provider's own
  login on that one machine, never the default.

## Managing it

Everything an owner does to the gateway as a whole is one click on the gateway card's "…"
(`GatewayMenu`, `components/agents/gateway/manage.tsx`), and the same in Gateway settings' "Gateway
computer" row. Each runs quietly, like one click: one line on the card and in settings says what's
going, a failure is one line with Try again. Only removing asks first.

| Item | What it does |
|---|---|
| Move to… | Each of the owner's other machines (one that can't take it says why: `hostProblem`), and "A new sandbox" (rented and waited for as one click does; from a sandbox whose roll is behind, it's "Update the gateway"). Each row says THE NOTICE in brief: picking it is choosing where requests go out from. See "Moving it". |
| Restart | `gateway.restart`: stopped and opened again from what's stored. Accounts, keys, clients and `roll://` keys stay; circuits, cool-downs and sign-ins in progress don't. |
| Stop / Start | `gateway.configure` with `enabled` off or on: it stops listening, everything kept. |
| Settings | The owner's Gateway settings. |
| Remove model access… | Asks first, saying what goes. Every machine leaves (its endpoint removed, its key revoked), the gateway's machine stops it and signs out of every account (`gateway.remove`: sign-ins, keys, usage and log deleted; a machine that's away forgets it as it next connects), and the plan goes. When the gateway ran on the sandbox one click rented (`model-access`), it then asks whether to delete that sandbox too. |

### Moving it

`POST /v1/code/agents/{owner}/gateway/move {to}` → `GatewayMoved {plan, left?, wiped}`
(`agents/gateway.rs`, `move_gateway`). The owner's only (agents get a 403). The gateway keeps its
settings (port, upstreams, routes, aliases, prices, options), every account's sign-in and every
upstream key; nothing secret is ever readable outside the two daemons:

1. The relay reads `to`'s seal key from `to`'s own `hello`, never from the caller, and binds
   `to`'s `roll://` upstream keys as `gateway.configure` does.
2. **`gateway.export {move_id, seal_key}`** to the gateway's machine: it seals its upstreams' keys
   and its accounts' tokens (with what can't move, below) to that key with the context
   `roll-gateway-move:<move_id>` and answers only the box (`gateway_exported`; at most 2 MiB).
   Nothing changes there.
3. **`gateway.import {move_id, settings, sealed}`** to `to`, with the box exactly as it came: `to`
   opens it (only it can, and only for that move), stores the keys as `gateway.key` does, takes the
   accounts in beside any it has, starts the gateway, and answers what it took and what it
   couldn't (`gateway_imported`). The settings are the old machine's without its listen addresses
   (its tailnet, its LAN).
4. Once `to` took it in, the plan names `to` without URLs (they were the old machine's network),
   and every member joins again: `to` itself on loopback, the others through roll's relay (a
   forwarded port; the owner can add addresses of `to`'s in Gateway settings later). A member
   that's offline joins as it next connects (`member_hello`).
5. The old machine forgets the gateway (`gateway.remove`): its sign-ins, keys, usage and log are
   deleted, so two machines never use one sign-in's rotating tokens. When it doesn't answer, it's
   noted (`agent_gateway_retired`) and it forgets the gateway as it next connects, unless it's the
   gateway's machine again by then (`wiped: false` says so).

**A gateway too old to export** (a roll from before moves answers `gateway.export` as every roll
answers a command it doesn't know, `agent_proto::UNKNOWN_COMMAND`) still moves: `to` gets
`gateway.configure` with the same settings instead of step 3, and nothing sealed goes. `left` names
what stayed, word for word so the dashboard can count it: each upstream's sealed key
(`MOVE_OLD_KEY`: add it again), each account (`MOVE_OLD_SIGNIN`: sign in again) and the public
address's keys. A `roll://` key moves anyway (the relay binds it to `to`); a 1Password one is read
on `to`. Steps 4 and 5 are the same.

`gateway.export` and `gateway.import` come from roll's relay only: `…/commands` refuses them (403),
so no browser can have a gateway's sign-ins sealed to a key of its own. The relay keeps the box
only in memory, for the one request, and never logs it.

Until step 4, a failure changes nothing: the old machine keeps serving with everything it had, and
`to` removes what it took in (when it had no gateway before). A move that fails is said in one
line with Try again; a move to a new sandbox waits for the sandbox it rented rather than renting
another.

What doesn't move, said by name in `left` (the line after the move lists each):

- an account that was signed out ("sign in again");
- a 1Password key (`op://`) the new machine can't read: it's read where the gateway runs;
- the usage and the request log, which start fresh on the new machine (the old machine's go with
  it).

An account whose token the old machine renews in the seconds of a move may need signing in again.

## The popup

Clicking the gateway card on the canvas opens its popup (`components/agents/gateway/popup.tsx`);
the card itself stays small. The popup is the whole window's: portaled to the page's body, its scrim
over the dashboard's sidebar and header and the agents page alike, sized to the viewport. Its header says what it is and where it runs (state, computer,
accounts, machines and keys, Public), with Move to…, the card's "…" (`gatewayEntries`) and close.
A nav on the left picks one pane, and its foot says THE NOTICE once: requests go out from the
gateway's computer.

| Pane | What it shows |
|---|---|
| Overview | Status (healthy, how long it's been up and where; an upstream that isn't answering or an account that needs a sign-in), this week's tokens and requests, the share of errors, and the accounts: each one's provider mark, state (resting while it cools down) and share of the week's tokens through accounts. |
| Usage | Tokens, requests (against the span before) and what they're worth at list prices (and how much of it went through API keys), over a day, a week or a month; a stacked chart by model (each model's maker's mark in the legend when its name says); one list grouped by key, machine, model or account. All `gateway.usage` (by `client` and `account` too). |
| Accounts, Machines and people, Request log, Settings | Gateway settings' own rows (`GatewayRows` with `parts`) show sign-ins, members, the log, and the computer, upstreams, routes and options. Machines and people also has Guest access for sharing a key by link. |
| Connect | The public address: Public on or off, its URL, and its keys (name, the tools it was used from, its last four, its limits, this week's tokens and when it was last used). New key makes one (see "Keys"); a row opens its usage and limits; ⋯ has Copy setup (`roll connect`, which asks for the key), Limits and Revoke (asked first). |

## Your model access

Everyone who uses the gateway gets a page of their own in the same popup (`components/agents/
gateway/me.tsx`, loaded when it opens): the owner, its org's admins and its org's members, signed
in. Its header switches between **You** and **Whole gateway**; only whoever manages the gateway
sees the switch (a member sees only You). The gateway card's "…" opens Whole gateway for a manager,
and every way in that's about the person (the account menu's "Your model access", the You button on
the card and in the popup's header) opens You.

| Part | What it shows |
|---|---|
| Header | Their avatar, "Your model access", and who they are on it: name, role and org, and the gateway's computer. |
| Numbers | Their tokens this week (and their share of everyone's), their requests (against last week), and what that's worth at list prices ("you paid $0" when subscriptions carried it all). |
| Your accounts | The subscription accounts they connected: provider, name and email, plan, how much of the week's tokens it carried, its state (resting while it cools down, paused). ⋯ has Sign in again, Pause or Resume, Remove. They manage them alone; everyone on the gateway shares them. Connect another is a tile per provider (connected ones say how many), and, for a manager, API key. |
| Your computers | Their keys for the public address: name, the tools seen, last four, last used. New key makes one ("Keys"); ⋯ has Limits (a member reads them) and Revoke. Then the address, and `roll connect` to set one up. |
| What you used | This week's models through their keys, each with its maker's mark. |
| Your limits | What their keys allow, or unlimited for whoever manages the gateway. |

**What's theirs.** Every account and key records who added or made it: `added_by` on an account
(the host keeps it, `gateway.signin.start {added_by}`), `created_by` on a key (the relay's
`agent_gateway_keys` and the host). The relay sets it to the person asking, never from a body. A
person pauses, removes and signs in again only what they connected, and revokes only the keys they
made; whoever manages the gateway does it to anyone's. Each check reads the host's own answer on the
request (`gateway.status`, `gateway.signin.status`), never a copy.

**What they see of others.** `GET …/gateway/me` (`GatewayMe`) has their accounts and keys in full
and their week, asked of the host narrowed to their own keys (`gateway.usage {clients}`); of
everyone else only totals (everyone's tokens, all accounts' tokens) and each account's provider and
state. Never another person's email, key or usage, whoever asks: the Whole gateway view is where a
manager sees those.

**Bounds.** Someone who doesn't manage the gateway connects at most 16 accounts and makes at most 16
keys; `gateway.usage` narrows to at most 64 keys; the page lists at most 8 models. Requests side
by side never pass a cap together: each key being made and each sign-in started takes a place in
the relay's write that counts them (`agent_gateway_holds`), a key's given back as its hash is kept,
a sign-in's when it's cancelled or could no longer make an account (its expiry), so a person who
just finished one may wait out its sign-in window at the cap.

**Asleep or away.** The page never wakes the gateway's computer and never counts as its activity
(it polls every 20 s, and a sandbox must still go to sleep): it asks the host only while it's
connected, with commands that leave its idle window alone, and otherwise answers from its last
`hello` with `live: false`, saying quietly that it isn't connected.

### Members' limits

What a key may do (models, an expiry, tokens a day) is a manager's call, never the key's maker's
when they don't manage the gateway. The plan carries **members' limits** (`member_limits`, set in
the popup's Machines and people by whoever manages it), and every key of someone who doesn't manage
the gateway has exactly those:

- **Made with them.** `POST …/gateway/keys` gives a member's key the members' limits; limits a member
  sends are refused (403).
- **Per person.** A daily budget in them is the person's, not each key's (`KeyLimits::per_person`):
  the host counts every key the person ever made on it, revoked ones too (`client_people`), so
  revoking a key and making another never starts a fresh day, and more keys never mean more tokens.
- **Changed with them.** A manager changing them sends `gateway.client.limits` for every member's
  key the host reports, now and again as it next connects, so an older key never keeps looser
  limits. Limits set on one member's key by hand are put back to the members' at the next one.
- **None set** (the default): members' keys have no limits of their own, like a manager's; the
  gateway's routes and the 16-key cap still hold. A manager sets them to tighten that.
- **Bots they ask.** A turn a member asks an org's bot runs on a key of the bot's for that member,
  with exactly the members' limits, its tokens counted in the member's day with their own keys
  (`KeyLimits.person`, kept in `client_people`), its usage the bot's. The bot's own key takes the
  members' models. Both change with the members' limits, like a member's keys (docs/code/bots.md
  §6.1).

A manager's own keys keep the limits they choose.

### Leaving

What a person made acts only at their rights now:

- **Their keys** work at the public address only while they're the owner or in its org, asked on
  every request with no cache (`gateway_people::maker_in`): out of it, a key is answered as an
  unknown one. Leaving also revokes them (`revoke_pending`, sent to the host now or with its next
  `hello`), so the host's own addresses refuse them too. A key from before makers were recorded is
  the owner's admins'. The org's bots' keys for the turns they asked are revoked in the same write.
- **Their accounts** are paused on the host (`gateway.account.pause`), not removed: the
  subscription is the person's, so it stays theirs to remove. rolld calls
  `Code::gateway_person_left` on `org.lost`, `org.remove` and `org.leave`; roll code asks whether
  they're still in the org (a demotion changes nothing here) and records them in
  `agent_gateway_departed`, settled now or as the host next connects.
- **Out of the org**, they still pause, resume or remove an account they connected
  (`PATCH`/`DELETE …/gateway/accounts/{id}`, signed in as themselves), and nothing else of the
  gateway: another account is a 404, told from the host's last `hello` before it's woken.

### When an account stops working

Whoever connected it is told (docs/notifications.md), and so are the owner's admins when a provider has
no account left. The relay decides from the accounts in the host's `hello` and settings
(`code-control/src/agents/gateway_alerts.rs`), each time they change:

- **Signed out**: the provider refused to renew the sign-in.
- **Refused**: still signed in, but the provider answered 401 or 403 to at least three requests in a
  row over at least five minutes, with nothing served in between (`refused_since`). A plan that ended
  looks like this. An account nobody uses isn't asked, so it's noticed at its next requests.
- **None left**: every account of a provider is one of those or paused, and the gateway has no API key
  of its own for that provider. This one waits a minute, for whoever is signing in again.

A cooling account, one that failed for a moment and a paused one tell nobody. It's over when the
account works again, is removed or paused, or the gateway moves. While the host is off nothing changes:
what ended meanwhile is told when it's back. The notice names no address except in email, and opens
"Your model access" (`/dashboard?model-access=<owner>`), where Sign in again is.

## THE NOTICE

When a machine uses the gateway, every AI request from it goes out from the gateway's computer:
from its network and its IP address. The providers see that computer, not the machine the agent
runs on.

roll says so plainly, with the gateway computer's name, everywhere the gateway is chosen or used:

- in setup, which the owner acknowledges (`GatewayPlan.acknowledged_at`);
- in the Gateway section's list of machines;
- in a member's machine settings (its endpoint and its providers' rows);
- on the canvas's gateway card, as one line ("Requests go out from <computer>") with the whole
  notice on hover and focus;
- in the new-sandbox dialog when new sandboxes join;
- beside "Set up model access" (pressing it is the acknowledgement), and beside "Use roll gateway on
  <machine>" ("One click");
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

### Bots on it

The owner's bots run on the gateway by default once it runs (docs/code/bots.md §3.1 and §6.1,
credential `gateway`; an org's pool still comes first). A bot doesn't join as a machine. Each
turn's `bot.start` gives its agents the gateway as their endpoint for that turn only:
- **Its keys.** They're the bot's own, one per home and per member who asks it, made by the bot
  (`created_by: bot_…`), named `@<handle>` (`@<handle> for @<member>`), for no machine, and sealed
  by the host to the home. The home keeps the box, and the relay keeps only the client's id
  (`bot_gateway_clients`) and the key's hash (`agent_gateway_keys`).
- **Their limits.** A member's turns run under the members' limits in the member's day; the bot's
  own key takes the members' models and daily tokens from the bot's monthly budget ("Members'
  limits"). A turn's money is reserved against the bot's budget before anything is issued, its
  month counted from the gateway's usage by the bot's keys too.
- **Their end.** They're revoked like members' keys (`revoke_pending`, sent now or at the host's
  next `hello`): when the bot is deleted, paused or e-stopped, its credential or home changes, the
  member who asked leaves, or the home lost the key or dropped it (`key_gone`, `bot_started`'s
  `dropped`).
- **Its address.** On the gateway's own computer it's loopback. A member home uses its member
  URL. Otherwise it's a plan URL, or a port the relay forwards, which the relay lets through for
  a home holding a bot's key.
- **Usage.** The popup's usage by key shows the bot as itself, with its face and the "bot" chip.
- **No account.** When the gateway has no account for the bot's provider, its turn holds
  (`gateway_no_account`), and the bot says "Connect Claude to the gateway", which opens Accounts.

### In an organization

A person's gateway can run the organizations they run too (`code-control/src/agents/gateway_share.rs`;
the user's request: sign in once, use it everywhere). The popup's **Organizations** has a switch for
each; an organization without a gateway offers it as "Use your model access here", in the popup,
Gateway settings and its bots' settings.

- **One gateway, several organizations.** An organization uses one person's at a time
  (`agent_gateway_shares`, one row per organization). It's a live link, not a copy: an account
  connected or removed in the person's space counts in every organization at once.
- **Who may.** Only the person, for an organization they run, and either side stops it. It stands
  only while they still run the organization and it has no gateway of its own (`stands`), asked on
  every use and never cached. Setting one up there ends it, and so do leaving and removing the
  person's gateway.
- **What runs on it.** The organization's bots (credential `gateway`, labelled "@ana's model
  access"), and its sandboxes, which join as they connect. Its members' own computers don't.
- **Keys, never sign-ins.** The accounts stay on the person's machine. The organization gets keys,
  each sealed by that machine to the sandbox or home that uses it. Its admins see which providers
  there are, and no account or email.
- **How it's reached.** At the gateway's public address, since the person's machine and the
  organization's may be linked to different nodes. A share's key (`agent_gateway_keys.org_id`) is
  taken there only while its share stands, whether or not the address is on for the person's own
  keys. A roll that serves no public addresses can't share (409).
- **Across nodes.** A command for the host runs where the person's agents are
  (`agents:<person>`), and joining the organization's sandboxes where the organization's are, through
  `Code::to_owner`.
- **Limits.** The person's own turns have none. Everyone else there has the members' limits of the
  person's gateway, and the organization's sandboxes count together as one member.
- **The end.** Every key is refused at once, revoked on the host now or at its next `hello`, and the
  sandboxes drop the endpoint the same way. Both are in the organization's audit log
  (`gateway.shared`, `gateway.unshared`).

### To an organization

A person can also hand their gateway over, for good: the popup's **Organizations** › Move it to an
organization › Move to…. It asks first, rents a small sandbox in the organization (billed to it),
and then it's the organization's own: `POST …/gateway/move {to, org}`, `to` being one of the
organization's machines (`code-control/src/agents/gateway_handover.rs`).

- **Who may.** Only the person, signed in, to an organization they run that has no gateway of its
  own. An organization's gateway doesn't move out of it: other people's accounts may be on it.
- **How it goes** is "Moving it" above, step for step: sealed by the old machine to the seal key in
  the new one's own `hello`, only ciphertext through roll, and a failure before the new machine took
  it in changes nothing.
- **What goes with it.** The accounts, upstream keys and settings; the members' limits; and the
  public address with the keys and guest links made for it, so a tool set up with one keeps working.
  The organization's admins manage all of it from then on.
- **Who stays on it.** The organization's sandboxes that used it through a share become its own
  members. Its bots get a key of the new machine's at their next turn.
- **Who stops.** The person's own machines and bots, and every other organization it was shared with,
  now or as they next connect. To use one gateway in several places, share it instead.
- **An account stays its person's.** Leaving the organization pauses it there, as for anyone.
- It's in the organization's audit log (`gateway.moved_here`).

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

## The public address

Machines roll runs agents on reach the gateway as members. Any other computer (a person's laptop,
a CI runner, a script) reaches it through its public address, with a key of its own.

- **One address per gateway**, `https://<owner>-<four letters>.gateway.roll.sh`
  (`ROLL_CODE_GATEWAY_URL`'s host, `gateway.roll.sh` behind roll's edge): readable, not a
  secret, made the first time it's turned on (`agent_gateway_slugs`), and the same after the
  gateway moves. Turned off, every request to it is refused at once and the keys are kept. A
  self-hosted rolld (not behind the edge, `ROLL_EDGE`) serves no public addresses unless
  `ROLL_CODE_GATEWAY_URL` is set.
- **One key per person or computer**, named, with optional limits (`KeyLimits`): the models it may
  use (every model, a family like `claude-*`, or a pick), an expiry, and a daily token budget
  (UTC days). The gateway checks them where it counts usage: a model outside the list is a 403
  (and missing from `/v1/models`), a spent day a 429 with `Retry-After`, an expired key a 401.
  The models hold for what's asked of an upstream too: a route's target (a wildcard's, an alias's)
  naming a model the key can't use is dropped, and a request left with none is a 403. Each
  request holds what it could use (its input, about four bytes a token, plus its `max_tokens`, or
  4,096 when it names none) against the day's budget while it runs (`model-gateway/src/budget.rs`),
  let go once its real usage is in the store, so requests in parallel can't go past it together:
  one that doesn't fit is a 429 saying how many tokens are left. Revoking a key stops only it.
- **The route.** The name resolves to roll's edge (DNS only, not proxied, so streams and 32 MiB
  bodies pass; `gateway.roll.sh` and `*.gateway.roll.sh` in `deploy/cloud/cloudflare/zones.json`). rolld's API router has a layer in front of its gate
  (`code_control::agents::public::route`) that decides by `Host` alone, through the slug lookup:
  nothing in a request but its host names the gateway. In a cluster the request runs where the
  owner's agents are (lease `agents:<owner id>`); the hop keeps the client's `Host` and the owner
  reads the slug from it again (no header names it). There the relay opens a stream to the
  gateway's machine over the link its daemon keeps (the frames, windows and limits of
  "Reachability"), as it does for a member through roll: the host opens no port, and an `open` from
  roll's own end goes to the gateway's loopback listener. The request goes on over HTTP/1.1 in that
  stream and its answer, SSE too, comes back as it comes.
- **Streams of their own.** At most 32 public streams at once per owner and 8 per key (the host
  takes 128 in all), a 429 past them. Their frames go on a queue of their own on the host's link
  and wait for room there, so they never fill the queue members' streams use. A stream that moves
  nothing either way for 16 minutes closes, and so does one whose client stops reading the answer
  for a minute.
- **What passes.** The five APIs of "Inbound" (`/health` and anything else is a 404), bodies up to
  32 MiB (413), and a request's headers less roll's own (`x-roll-*`), cookies, `Forwarded`,
  `X-Forwarded-*`, `CF-*` and hop-by-hop ones.
- **Logs** say the route pattern, the status and the time; never the slug, a key or a header.
  roll's edge logs the host as `gateway`.

### Keys

A public key is the gateway's own client key, not a roll token. **Why not a roll-access grant:**
what a key may do is the gateway's (models, a day's tokens, an expiry, counted where the tokens
are), which scope rules (product × resource × action) can't say, and the gateway already checks a
key on every request where its usage is. A grant beside it would be a second permission system for
the same requests. The relay keeps only what it needs to refuse at the edge.

- **Made on the host.** `gateway.client.issue {public: true, machine: null, limits, by}` mints
  `rgk_` + 260 random bits + a CRC-32 checksum (`roll_auth::credentials`, like roll's tokens), keeps
  its SHA-256 only, and answers it sealed to the asker's one-time browser key with
  `roll-gateway-public-key` (never as an endpoint's key), with its hash. The browser uses a fresh
  P-256 key so the same flow works with a relay or host in FIPS mode. The dashboard opens it and
  shows it once. The relay keeps the hash (`agent_gateway_keys`), never the key; a host too old to
  answer the hash has the key revoked again (409).
- **Checked twice, every request, never cached.** The relay refuses a key that isn't a live public
  key of this owner (the hash looked up now), or whose maker is out of the owner's org now
  ("Leaving"), before anything reaches the host; the host checks it again in constant time with its
  limits. A revoke takes effect at the relay at once and on the
  host now or as it next connects (`revoke_pending`, sent with its `hello`).
- **Leaked keys are revoked.** The checksum lets roll's scans find them
  (`Access::on_leaked("rgk_")`: a key landed in a roll repo, or GitHub's secret scanning), and
  `Code::revoke_leaked_gateway_key` revokes it like Revoke does; a member machine's leaked key is
  replaced when the machine next connects.
- **Failures are counted per source address** (each node its own; an IPv6 address by its /64, and
  past 100,000 sources the least recently seen is forgotten): after 20 in 10 minutes the source's
  failures wait, twice as long each time up to 15 minutes (429). The key is looked up first: a
  live key is never refused for its address, so one bad client behind an office's, a CI's or a
  carrier's address doesn't lock out the others there. A key never goes in a log, an error, the
  request log, a `Debug` or a command line roll runs.
- **Moving** the gateway carries its public keys (their hashes, inside the sealed box) and keeps
  their ids, so the relay's records stay right and every key keeps working.

### Guest links

In the gateway's **Machines and people → Guest access**, choose **Create link**. Give the
guest a name you'll recognize in usage reports. Check which models they can use, their daily
token cap and their key's end date. If the public address is off, the button asks to turn it on.
That also makes existing keys usable again.

Copy the link before closing the dialog and send it privately. **The first person to claim it gets
the key.** Anyone with the link can do that. Opening it or loading an email preview doesn't use it.
The guest chooses **Get my key**, saves their key and the gateway URL, and can run `roll connect`
to set up their tools. They need no roll account and get no access to the team or its projects.
Use **Revoke** on the guest's row to cancel a pending link or stop a claimed key. After the guest
claims it, **Limits** on that row shows the key's usage and lets a manager change its limits.

- A link lasts 24 hours or until the key's earlier end date. Claiming it spends it. The key
  has its own end date and can keep working after the claim deadline. The initial limits are a
  snapshot of the members' defaults unless the manager changes them. The daily budget is per key.
- Only the manager creating the link gets its `rgl_` token. It goes after `#` in
  `/agents/connect/<owner>#<token>`, outside the HTTP page request. Only an explicit claim sends
  it to the API, with a fresh browser public key. The relay stores a hash and reserves the claim
  while the host issues the key. It checks the manager and public address again before replacing
  the hash with the client id in the same transaction that activates the key. If the host is
  unavailable, the guest can retry. A leaked pending link is revoked by secret scanning.
- The host seals the new key directly to the guest, as in "Keys". The manager who shared the
  link is its `created_by`. If they lose management rights, claims and guest keys pause. The
  guest keeps their individual limits if access resumes. Leaving the org invalidates that
  person's links and keys. No email address or new membership is needed.

### `roll connect`

`roll connect` (`crates/roll-cli/src/connect.rs`) asks for the key without showing it (or reads it
from stdin when it's piped: `roll connect < key.txt`); it never takes it as an argument, so the key
stays out of the shell's history and the process list. It asks
`GET https://gateway.roll.sh/v1/connect` (the bare domain, the key as a bearer token) for the key's
address and name, then sets up what it finds: Claude Code (`ANTHROPIC_BASE_URL` and
`ANTHROPIC_AUTH_TOKEN` in `~/.claude/settings.json`, readable by its owner only), Codex
(`[model_providers.roll]`, Responses at `<address>/v1`, its key from `ROLL_GATEWAY_KEY`) and
opencode (a `roll` provider with the gateway's Claude models). The variable is set from
`~/.roll/gateway.env` (0600) by a marked block in the shell's startup file.

- **Files** are written whole through a new file made 0600 before anything is in it, then moved
  into place, so a key is never in a file others can read, even for a moment. A file that's a link
  (dotfiles) is written through to where it points and stays a link; a link to nothing is left
  alone. A file that was there is copied to `~/.roll/connect-backups/` (0600) first.
- **Undo.** Each change is written down first (`~/.roll/connect-undo.json`, 0600, with what each
  value held before and a hash of what roll set). `roll connect --undo` puts a value back only
  where it's still what `roll connect` set; anything changed since is left as it is, and it says
  which. Connecting again undoes the last connect first.

The New key dialog shows `$ roll connect` (with `--gateway` off roll's own domain) beside the URL
and the key, each with Copy; it asks for the key. The keys list's Copy setup copies the same.

## Routing

For a request asking for model `m`:

1. **Candidates.**
   - **Route**: the most specific route for `m` (exact, then the longest prefix ending in `*`) gives
     its targets in order, each an upstream and the model name to ask it for. An alias is a route
     that renames the model.
   - **No route**: every enabled upstream that serves `m` (its `models` patterns, or what its
     `/models` listed). Higher `priority` comes first (`-1000` to `1000`; unset 0); ties keep the
     settings' order. A route's targets are sorted the same way by their upstreams' priority.
2. **Health.**
   - An open circuit skips the upstream until it half-opens: 5 failures in a row open it for 30 s,
     doubling up to 5 minutes; one request then tries it, and a success closes it.
   - A cooling upstream is skipped until its 429's `retry-after` (at most 10 minutes), unless
     cooling is disabled (`disable_cooling` on the gateway, or on that upstream to override it).
3. **Choosing among healthy credentials** (`routing_strategy`; unset `priority`):
   - `priority`: in the order above.
   - `round_robin`: take turns starting at each healthy credential.
   - `weighted_round_robin`: smooth weighted turns by each upstream's `weight` (`0` excludes it
     under this strategy; unset 1; at most 1,000,000).
   - A session goes back to the upstream it started on while that one is healthy, overriding the
     turn order for prompt-cache hits.
4. **Affinity** (`affinity`, on by default). A session goes back to the upstream it started on
   while that one is healthy, so prompt caches keep hitting.
   - Session ids come from Claude Code's and Codex's session headers, then `prompt_cache_key` or
     `metadata.user_id`.
   - At most 10,000 sessions are remembered, each for `affinity_ttl_minutes` (unset: 60 minutes).
5. **Failover.**
   - A connection error, a timeout, a 5xx, Anthropic's 529, a 401 or 403 (the owner's key is
     wrong) or an error event before a stream's first event moves to the next candidate, but only
     before the first byte reaches the client. A 404 moves on too, without counting against the
     circuit.
   - A 429 moves only to an upstream of another provider, and while it cools down every upstream
     of its provider is skipped. The named kinds are one provider each, whatever their host or
     key (two Anthropic keys, two Azure resources, two Bedrock regions); a compatible upstream is
     the provider at its host; two upstreams at one host are one provider. A 429 cools only the
     credential that answered it: the request moves to the next candidate in the order, even
     another key of the same provider (the pool the owner configured, as CLIProxyAPI), and a
     cooling credential is skipped until its wait passes.
   - A subscription upstream tries its accounts first: a 429 or 401/403 moves to its next account
     ("Subscriptions"), and only once all of them cool does the upstream.
   - Every upstream tried is in the log entry's `attempts`.

**Which API goes upstream:**

- the client's own API when the upstream speaks it (passed through: only the model name changes,
  and streams are byte-exact). A Chat stream is always asked for its usage
  (`stream_options.include_usage`), so its tokens count; the extra usage chunk is kept from a client
  that didn't ask for it;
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
| `subscription` | the `provider`'s own API ("Subscriptions") | an account's token, signed in on the host | per provider |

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

## Subscriptions

A subscription upstream (`kind: subscription`, `provider`) serves requests on the owner's own plan
sign-ins, the way CLIProxyAPI's logins do. Pooling several of them is the owner's call. Code:
`model-gateway/src/subscription/` (`providers.rs` names the CLIProxyAPI file each provider is
ported from, MIT: v8.1.4, unchanged in v8.1.20, and CLIProxyAPI's own Gemini CLI plugin).

- **Signing in** runs on the gateway's machine:
  - `gateway.signin.start {provider, flow?}` answers a URL, and a code for a device sign-in
    (`GatewaySignin`).
  - **Device.** The gateway polls the provider until the person approves (honouring its interval
    and `slow_down`), then keeps the account. `gateway.signin.status {id}` says `waiting`, `done`,
    `failed` or `expired`.
  - **Browser** (Claude, Gemini CLI, Antigravity, Devin, and Codex's other flow). The person
    pastes back the address their browser was sent to, or the `code#state` (Devin: the code) the
    page shows. It is sealed to the host with
    `roll-gateway-signin:<id>` (`signin_context`, `gatewaySigninContext`). `gateway.signin.finish`
    checks its state against the sign-in's and exchanges the PKCE code.
  - **Limits.** At most 16 sign-ins wait at once. A device sign-in waits until its code expires (at
    most 30 minutes) and a browser one 15 minutes. Answers are kept for 10 minutes.
    `gateway.signin.cancel` stops one.
  - **The first account of a provider** adds the upstream `<provider>-subscription` with the
    provider's default models, unless the settings already have one of that provider.
- **Where sign-ins live.** Accounts and their tokens live in the host's `gateway.db` (mode 0600,
  like `agent.db`) and nowhere else:
  - never in roll's control plane, relay or database;
  - never in a reply, `hello`, a log line, an error or `Debug`.
  - `hello` and `gateway.status` list accounts (`GatewayAccount`: provider, label, email, state,
    cooling) without a token.
  - `gateway.account.remove` deletes one. `gateway.remove` deletes them all with the database.
- **Renewal.** A token due within 5 minutes is renewed before it's used, one renewal at a time per
  account. A sweep every 5 minutes renews any token expiring within 15 minutes.
  - A renewal the provider refuses (`invalid_grant`, 400/401/403) signs the account out
    (`signed_out`, kept across restarts) until the person signs in again.
  - A renewal that only failed leaves an unexpired token in use.
  - A renewal that answers no new refresh token (Google's) keeps the old one.
- **Several accounts.** A session goes back to the account it started on; otherwise accounts take
  turns.
  - A 429 cools that account for its `retry-after`, the `retryDelay` of Google's `RetryInfo`, or
    Codex's `resets_at`/`resets_in_seconds` in the body (60 s without one, at most 6 hours), and
    the request moves to the next account.
  - A Claude 429 rests only what it limits, read from Anthropic's `anthropic-ratelimit-unified-*`
    headers: the 5-hour or weekly window rests the account, a model's own allowance rests that
    model on it, and one that names neither a limit nor a wait rests nothing (the client hears it),
    so one client's request never stops everyone's.
  - A 401/403 renews that account before its next use and moves on.
  - An outage or 5xx goes to the next upstream, as for a key. Three in a row rest that account for
    a minute.
  - Only when every account cools does the upstream cool; then the next upstream in the owner's
    order takes over, including an API key of the same provider (a Claude plan and an Anthropic
    key are one provider by host, but the pool moves between them as CLIProxyAPI does).
  - `attempts[].account` names the account tried. Usage is counted by upstream, as for a key.
- **Hosts.** Every URL is a constant on the provider's own host. A provider's answer that names a
  host (xAI's discovery, Copilot's API, Meta's base URL) is kept only when it's `https` on that
  provider's hosts. Auth calls read at most 256 KiB, take at most 30 s and follow no redirect.
  Tests point every provider at one mock (`set_provider_base_for_tests`), and only then may an
  address be private.
- **Cloaking** (`model-gateway/src/cloak.rs`, ported from CLIProxyAPI v8.1.20, MIT). Each
  upstream may set `UpstreamSpec.cloak` (the dashboard editor exposes it):
  - `mode`: `auto` (default on Claude and Codex subscriptions: cloak non-native clients; native
    clients pass through), `always` (cloak every non-native client), `never` (keep the caller's
    shape — `roll-gateway/<version> (<client's user agent>)` for subscriptions), `uncloak` (strip
    Claude Code identity from non-native requests).
  - Claude: `entrypoint` (`cli` or `sdk-cli`), `strict_mode`, `system_prompt_prefix`,
    `caller_system_as_reminder`, `cache_ttl` (`5m`/`1h`), `fingerprint_profile`
    (`claude-code-cli` for API keys), `timezone`, `inject_diagnostics`, and sensitive word
    replacements (`sensitive_words`, `sensitive_words_replace`, `sensitive_patterns_replace`).
  - Codex: `user_agent`, `originator` (default `codex-tui/0.154.0 …` and `codex-tui`).
  - Claude Code is recognized by `claude-cli`/`claude-code` in the user agent, `x-app: cli`, or
    `x-claude-code-session-id`; Codex by its user agents, `originator`, `x-codex-window-id` or
    `x-codex-turn-metadata` (ported from CLIProxyAPI).
  - Claude OAuth defaults follow CLIProxyAPI: Claude Code identity and billing blocks in `system`,
    caller system prompts moved to a mid-conversation system message (or a `<system-reminder>` on
    legacy models or with `caller_system_as_reminder`), a fake `metadata.user_id`, the CLI's
    headers and betas, and `diagnostics`. API-key upstreams keep the caller's shape unless set.
  - Antigravity and Devin keep their own-client presentation in `subscription/disguise.rs`.
  - Other subscription providers carry roll's documented identity (`X-Msh-Platform: roll-gateway`
    for Kimi, the provider's own auth headers, Code Assist's project in its envelope). Their
    client headers are not hidden.
- **Models.** `GET /v1/models` answers what each provider lists for the signed-in accounts
  (`providers::list`, all their plans together), asked every 10 minutes and by the background sweep,
  so a new model shows on its own. Gemini CLI and Devin have no list; for them, and while a
  provider's can't be read, `known_models` stands in. The list limits nothing: any name the
  upstream's patterns match (`claude-*`) is served, the day it comes out.
- **Codex's requests.** What OpenAI's Responses API takes and Codex's backend refuses is put right
  (`codex_input`): a plain-string `input`, `system` items, a call with empty arguments, and
  fields it doesn't know.
- **Testing** (`gateway.test`). A subscription is never asked to generate (that spends the plan).
  It's ready when one of its accounts is.

What CLIProxyAPI v8.1.20 (and its Gemini CLI plugin) signs into, and what roll built. Every
provider keeps several accounts, takes turns between them and moves to the next on a 429; removing
one leaves the others serving (`Accounts`, the same code for all of them).

| CLIProxyAPI login | Provider | Sign-in | Renewal | Requests go to | Speaks | Built |
|---|---|---|---|---|---|---|
| `claude` (`internal/auth/claude`) | `claude` | Browser, PKCE, the pasted `code#state` | Refresh token | `api.anthropic.com/v1/messages`, bearer and the OAuth beta | Messages | Yes |
| `codex` (`internal/auth/codex`, `sdk/auth/codex_device.go`) | `codex` | Device (default) or browser, PKCE | Refresh token | `chatgpt.com/backend-api/codex/responses`, always streamed, `store: false` | Responses (a client that asked for no stream gets the completed response) | Yes |
| `github-copilot` (`internal/auth/copilot`) | `copilot` | GitHub's device flow, then Copilot's token exchange | The exchange again | The API Copilot names (four `githubcopilot.com` hosts) | Chat, Responses; Messages for `claude-*` | Yes |
| `kimi` (`internal/auth/kimi`) | `kimi`, `kimi-ai` (`kimi.com`, `kimi.ai`) | Device | Refresh token | `api.kimi.{com,ai}/coding` | Messages, Chat, Responses | Yes |
| `xai` (`internal/auth/xai`) | `xai` | Discovery, then device | Refresh token at the discovered endpoint | `api.x.ai/v1` | Responses, Chat | Yes |
| `meta` (`internal/auth/meta`) | `meta` | Device, then a key Meta mints | None (the key doesn't expire) | The base URL Meta names (under `meta.ai`) | Responses | Yes |
| `gemini-cli` (the plugin `router-for-me/CLIProxyAPIPlugins/geminicli`: `internal/auth/oauth.go`, `internal/executor/request.go`) | `gemini-cli` | Google's browser sign-in (Gemini CLI's installed-app client), PKCE, the pasted loopback address; then Code Assist's `loadCodeAssist` and `onboardUser` find or make the account's project (a Cloud project of the person's own when the tier needs one) | Google's refresh grant (the refresh token is kept) | `cloudcode-pa.googleapis.com/v1internal:generateContent` and `:streamGenerateContent?alt=sse`, in the `{model, project, request}` envelope | Gemini's `generateContent` (`wire/gemini.rs`; every client API is translated to it and back) | Yes. Not ported: the plugin's `GeminiCLI/…` user agent and `X-Goog-Api-Client`, its several projects per account, and its switch to the `EXPERIMENTAL` release channel. |
| `antigravity` (`internal/auth/antigravity`, `internal/runtime/executor/antigravity_executor*.go`) | `antigravity` | Google's browser sign-in on the IDE's OAuth client and scopes, the pasted loopback address; then `loadCodeAssist` and `onboardUser` as the IDE (`ideType: ANTIGRAVITY`) find or make the project | Google's refresh grant on the IDE's client | `daily-cloudcode-pa.googleapis.com/v1internal:generateContent` and `:streamGenerateContent?alt=sse`, as the IDE: its user agent and the `{model, project, userAgent: "antigravity", requestType: "agent", requestId, request: {…, sessionId, labels}}` envelope | Gemini's `generateContent` (`wire/gemini.rs`, as Gemini CLI) | Yes, as the IDE (Limits). Not ported: replaying the IDE's session state, and CLIProxyAPI's updater fetching the IDE's latest version (the version is a constant in `disguise.rs`). |
| `devin` (`internal/auth/devin`, `internal/runtime/executor/devin_executor.go`, `helps/devin_wire.go`) | `devin` | `devin-cli`'s manual browser flow (PKCE, `cli_pkce_marker=1`): the code the page shows is pasted back and exchanged for a session token (a pasted session token is kept as it is) | None (the session token doesn't expire) | `server.codeium.com/…/GetChatMessage`, Connect-RPC protobuf, as `devin-cli`: its client metadata ("chisel"), a fingerprint per request, Sentry's trace header, no user agent | Its own protobuf (`wire/devin.rs`; every client API is translated to it, and its frames to a Messages answer) | Yes, as `devin-cli` (Limits). Not ported: CLIProxyAPI's rewriting of system prompts and tool descriptions, and its catalogue of model names (a model id goes through as it's named, `devin/` taken off). |
| `google-ultra` (`internal/auth/googleultra`) | n/a | n/a | n/a | n/a | n/a | No, not yet: it has no client of its own. The operator brings a Google OAuth client cleared for the restricted `generative-language.peruserquota` scope (`constants.go`, `config.go`); requests are DPoP-bound (`dpop.go`) to the Gemini API's Interactions endpoints. roll would need a verified Google client of its own and the Interactions wire. |
| `vertex` (a service account import) | n/a | n/a | n/a | n/a | n/a | Already built: the `vertex` kind is an API credential. |
| AI Studio (a websocket relay, `internal/wsrelay`) | n/a | n/a | n/a | n/a | n/a | No. It's a tunnel to a browser tab, not an account. |
| Gemini API keys | n/a | n/a | n/a | n/a | n/a | An API key, not a subscription: an `openai_compatible` upstream. |
| `qwen`, `iflow` | n/a | n/a | n/a | n/a | n/a | Removed from CLIProxyAPI in April 2026; nothing to port. |

Third-party plugins for CLIProxyAPI (outside its repo, not CLIProxyAPI's code) aren't in this
table: each would be looked at on its own, by the same rule.

**Translation.** The gateway translates where CLIProxyAPI does. Each request goes in the first API
its provider speaks when the client's isn't one of them, and `wire` translates every pair. A
Messages or Chat client reaches Codex and Meta (Responses), and a Responses client reaches a
Copilot `claude-*` model (Messages). Codex's always-streamed answer is collected for a client that
asked for no stream.

Gemini CLI is the one upstream no client speaks: every client's request becomes Gemini's
`generateContent` (`wire::gemini_request`: system instruction, function calls and responses with
their ids, tools as `functionDeclarations` with the JSON Schema keywords Gemini refuses taken out,
`thinkingConfig` from the request's effort), and its answer and stream become a Messages answer
(`wire::gemini_to_messages`, `GeminiStream`), which the client's own API is made from as for any
Messages upstream. A part's `thoughtSignature` rides back to the client as a `roll-gem:` thinking
signature and goes back on its part next turn; a function call that came with none is sent with
`skip_thought_signature_validator`, as CLIProxyAPI does. Another upstream never sees a Gemini
signature. Antigravity is the same Gemini wire inside the IDE's envelope.

Devin speaks only its own Connect-RPC protobuf (`wire/devin.rs`, ported from CLIProxyAPI's
`devin_wire.go`): every client's request becomes `GetChatMessage` (the system prompt, the turns
with their tool calls and results, tools with their JSON Schema as text, the conversation's id
from the account and the session), and its frames become a Messages answer or stream. Its errors
come in the end-of-stream frame of a 200; `resource_exhausted` (out of credits) is a 429 there, so
the request moves to the next account before anything reaches the client. A thinking block's
signature rides back as a `roll-dvn:` signature; another upstream never sees one.

**Other ways to Antigravity.** T3 Code drives Google's own Antigravity CLI over ACP, so its sign-in
stays on the machine that runs it: that's roll's agents' ACP providers ("Logging providers in",
agents.md), not a gateway sign-in. pi dropped Antigravity in v0.71.0 (April 2026). Neither offers a
gateway sign-in that isn't the IDE's.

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

- client (a machine's key or a public key), machine, project and thread;
- the model asked for;
- the upstream, its model and the account that answered (a subscription's, by its id).

It also adds a log row. `gateway.usage` sums the roll-ups by model, machine, client, account,
project, thread or upstream, in hours or days. A key's daily budget is read from the same roll-ups.

A stream that ends before its final usage (the client left, the upstream broke off, or it never
said) still counts: at least a token for each event passed on, and its input at about four bytes a
token.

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
| `gateway.client.issue {name, machine, seal_key, public?, limits?, by?}` | Mint a client key and answer it sealed to `seal_key` (`IssuedClient`; a public key with no machine, sealed with `roll-gateway-public-key`, its hash too; a public one is roll's relay's only) |
| `gateway.client.limits {client, name?, limits}` | Change a key's name and limits |
| `gateway.client.revoke {client}` | Revoke a client key |
| `gateway.test {upstream?}` | Check one upstream, or all of them |
| `gateway.remove {}` | Stop, and forget settings, keys, clients and history |
| `gateway.status {}` | Health of the gateway and its upstreams (query) |
| `gateway.usage {from, to, by, bucket, clients?}` | Usage (query), narrowed to some keys when `clients` names them (at most 64) |
| `gateway.log {after?, before?, limit, errors}` | The request log (query) |
| `gateway.log.body {seq}` | A logged request's bodies (query) |
| `gateway.signin.start {provider, flow?, added_by?}` | Start signing a plan's account in on the host (`GatewaySignin`: URL, code), for `added_by` (a roll user id, set by the relay: the person asking) |
| `gateway.signin.finish {id, sealed}` | A browser sign-in's pasted address, sealed with `roll-gateway-signin:<id>` (`GatewaySigninStatus`) |
| `gateway.signin.status {id}` | Whether a sign-in finished (query) |
| `gateway.signin.cancel {id}` | Stop waiting for a sign-in |
| `gateway.account.pause {account, paused}` | Rest an account (no request goes to it; it stays signed in) or put it back in the turn |
| `gateway.account.remove {account}` | Sign an account out (its tokens are deleted) |
| `gateway.restart {}` | Stop it and open it again from what's stored ("Managing it") |
| `gateway.export {move_id, seal_key}` | Its keys and sign-ins sealed to `seal_key` with `roll-gateway-move:<move_id>` (`gateway_exported`; roll's relay only) |
| `gateway.import {move_id, settings, sealed}` | Run the gateway here with `settings` and what the box carries (`gateway_imported`: what it took, what it couldn't; roll's relay only) |

The owner's plan is on the relay (`GatewayPlan`, docs/code/http-api.md, "Gateway"):

| Route | Effect |
|---|---|
| `GET/PUT/DELETE /v1/code/agents/{owner}/gateway` | Read, set or remove the plan |
| `POST …/gateway/members` | Join a machine |
| `DELETE …/gateway/members/{machine}` | Leave |
| `POST …/gateway/move` | Move it to another of the owner's machines ("Moving it") |
| `PUT …/gateway/public` | Turn the public address on or off ("The public address") |
| `POST …/gateway/keys` | A key for the public address, sealed to the asker |
| `DELETE …/gateway/keys/{client}` | Revoke one (a member: one they made) |
| `POST …/gateway/links` | Create a one-time guest link and show its token once. With `enable_public: true` it also turns the gateway's public address on, which makes every existing key work there again |
| `GET …/gateway/links` | List pending links and claimed guest keys |
| `DELETE …/gateway/links/{id}` | Revoke a guest's link or key |
| `POST …/gateway/links/claim` | Exchange a live link for a key sealed to the guest, without a roll account |
| `GET …/gateway/me` | The person's own page ("Your model access") |
| `POST …/gateway/signins`, `GET/DELETE …/gateway/signins/{id}`, `POST …/gateway/signins/{id}/finish` | A sign-in of the person's own, started, read, cancelled and finished on the host |
| `PATCH/DELETE …/gateway/accounts/{account}` | Pause, resume or remove an account (a member: one they connected) |

Changing the host while machines use it is refused (remove them first); moving it is how it
changes machines with them.
