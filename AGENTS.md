# roll — agent guide

Monorepo for roll, serverless infrastructure. Use pnpm for the web side (`apps/*`, `packages/*`) and a Cargo workspace for the Rust side (`crates/*`).
`apps/dashboard/AGENTS.md` has the dashboard's TanStack Start rules (routes, loaders, server functions, env).

## Brand

- The name is **roll**, lowercase. Never write "roll.sh" in a logo, lockup or UI title.
- roll code's tagline is **keep the code rolling**. It's lowercase in UI strips and footers, and starts with a capital at the start of prose.
- **Horizon is THE logo.** It is a dome cut into three horizontal bands that sits on a base line.
  - It is `HorizonMark` / `RollLogo` in `@roll/brand`.
  - The same mark is used in the header, sidebar, favicon, avatar and every other place where the logo appears. Don't invent variants.
  - It has to be recognisable at 16px.
- **The dot globe (`RollMark`) is a hero/status visual, not the logo.** Use it big: hero sections, loading screens and status. Never put it in a header.
- **A bot's avatar is a face in a hexagon** (`BotAvatar`, `apps/dashboard/src/lib/bot-face.ts`), never blocks like a person's or an org's, and it always has the "bot" chip beside its name.
- **A person's or an org's default picture is blocks** (at the user's request; `Portrait`, `apps/dashboard/src/lib/portrait.ts`):
  one solid mirrored figure on a 5×5 grid, in one of ten colours, both from the name. A person's is
  round, an org's a rounded square. It's the same everywhere and at every size: never a letter or an icon instead, never grey.
- Geometry lives in `packages/brand/src/geometry.ts`.
  - Never redraw the mark by hand.
  - For static output, use `horizonSvg`, `avatarSvg` and `markSvg`.
  - After changing geometry, regenerate the assets with `pnpm --filter @roll/brand export`.

## Aesthetics

- The style is minimal and monochrome, Vercel-like but quieter.
  - Dark-first: `#000` background, `#ededed` foreground, with hairline borders (`--line`, `--line-2`).
  - Light mode is a full override, not an afterthought.
- **Accent is a subtle blue, `#4c8dff`** (`#2065df` in light mode, where `#4c8dff` is too light
  to read as text; ok and danger darken there too), and is used sparingly:
  - one accent dot on the globe
  - active or busy states
  - the primary text link
  - Never use orange. Never use gradients for decoration.
- Colours come from the CSS variables in `apps/dashboard/src/globals.css` (Tailwind classes such as `bg-panel`, `text-muted`, `border-line` and `text-accent`) and from `@roll/brand/tokens` in JS.
  - Don't hard-code hex values in components.
- **Exception: colour that says something** (at the user's request). A language has its own
  colour wherever it's named (`apps/dashboard/src/lib/language-colors.ts`: one lightness for all of
  them, `--lang-l`), and a person's profile (`components/owner/profile*.tsx`) colours its kinds of
  contribution, tokens and models with the chart tokens (`--viz-*`; landings are the accent). A bot
  has its own colour (`avatar.color`, one of ten `--bot-*` tokens in globals.css, one lightness like
  the languages'): its head's fill and a faint tint behind its sidebar row and panel header, never
  text, a button or a state; only a blocked or failed head has a marker, muted or danger. A
  resource on a project's canvas has its kind's colour (`--kind-*` in globals.css): its card's ground
  and edge, and the charts on its page. Its mark (`components/resource/face.tsx`) is roll's in that
  colour, or the logo of what runs there in the logo's own. Another company's logo is in its own
  colours everywhere (`--logo-*`, set in the mark itself: Claude's orange too; OpenAI's is the
  text's), never tinted to a state. A
  repository's pages (`[data-repo-page]` in globals.css) sit on slightly lighter neutral greys and
  colour what means something: folders, links, the activity chart, a landing, a person's portrait.
  They keep to the repository: no bots, drawings or background effects there. Still
  no orange, and never colour as decoration.
- Type is Geist Sans for UI and Geist Mono for ids, code and numbers.
  - Headlines use tight tracking (`-0.04em` to `-0.05em`) and weight 600.
  - Body text is 13–14px in the dashboard.
- Icons are `lucide-react` at 14–16px with a 1.5 stroke.
- Spacing is generous. Panels are flat (`bg-panel`, 1px border, radius 8–12) with no drop shadows.
- **Exception: what floats** (at the user's request). A menu, a picker, a hover card or a tooltip
  anywhere is `pop` (globals.css): no border, a fill a clear step lighter than every panel (`--popover`), a top
  highlight and a soft deep shadow. It grows out of its trigger: `pop-in` where it's mounted to open, `pop-fold` where it's
  always there and `inert` while closed, `Pop` or Base UI's (`popupMotion`) in agents. Never a floating panel
  in `bg-panel`, nor one with a line around it. Rows inside one hover with `bg-fg/[0.06]`, not `bg-panel-2`.
- **Exception: the agents surface and the dashboard's frame** (`/dashboard/agents`, desktop
  Agents window; the dashboard shell, its projects sidebar and Bots section, the teammate panel and the project canvas). At the user's
  request they have layered surfaces, soft shadows on floating things, glass popovers and
  Linear-style weights. Their rules are in `docs/code/agents-design.md`. Everything else above still
  applies there (accent, no orange, Horizon, motion).

## Motion and interactivity

The product should feel alive: dots react to the cursor and the marks "think". Every animation must still be calm and must honour reduced motion.

- **States.** These are shared by every mark: `idle | thinking | deploying | success | error | sleep`.
  - Drive them through `MarkStateProvider` (`useMarkState().play(steps, then)`) so the header logo, hero globe and dashboard all react together.
  - Don't run a separate local animation for these states.
- **Horizon (logo):**
  - Solid at rest.
  - It dissolves into dots when the pointer comes close or when the state is busy.
  - Effects per state:
    - thinking: a horizontal sweep
    - deploying: rows rise
    - success: a ripple
    - error: red plus a small jolt
    - sleep: alpha 0.45
  - Below 56px it uses one row of dots per band plus a 0.2 ghost silhouette, so the shape always reads. Keep hover working at small sizes.
- **Globe (`RollMarkEngine`):**
  - Spring physics.
  - The pointer repels and glows nodes (`reach` controls the radius).
  - Clicks send a burst ripple.
  - It can morph into the horizon formation.
- **DotField** is the background grid. The cursor makes it swell and glow, clicks send ripples, and it sweeps while thinking. Use it behind heroes and "network" cards, never behind dense text.
- **AI "thinking" UI** (`components/ask.tsx`):
  1. The mark switches to `thinking`.
  2. Step lines appear with the `.shimmer` text effect.
  3. The answer streams in with a `.caret`.
  4. The mark plays `success`.
- **Rules for every animation:**
  - Use canvas plus `requestAnimationFrame` for anything with more than a handful of moving parts, and CSS for simple fades (`.rise`).
  - A canvas draws through `useDrawing` (an engine through `drawing`, a pattern through `tiled`) from
    `@roll/brand`, never in a bare `useEffect`: a browser can refuse a canvas, and an effect that
    throws takes the whole page with it.
  - Pause offscreen with IntersectionObserver.
  - Use `useReducedMotion()`. When it is on, render the static final frame, but still reflect state changes.
  - Resolve CSS colours through `resolveColor` (Tailwind v4 emits oklch). Engines cache colours, so call `setOptions` when the theme changes.
  - Ease with springs or ease-out curves. Keep durations at 150–300ms for UI and around 1–2.4s for state loops. Avoid bounce and avoid flashing.
  - Passing `undefined` to engine `setOptions` must not reset an option. Keep that filter.

## Code conventions

- **TypeScript:**
  - React 19 and TanStack Start (Vite, file routes in `apps/dashboard/src/routes`, SSR).
  - Run `pnpm typecheck` before you finish. The route tree (`src/routeTree.gen.ts`) is
    generated by `vite dev` and `vite build` and committed; rebuild after adding a route.
  - Brand components are client components that take `size`, `state`, `interactive` and `accent` props.
- **Landing:** before a pull request lands, `node scripts/pr-reverts.mjs <number>` must pass. It
  fails (exit 1) when the branch leaves a file as an older main had it, or deletes a file another
  pull request just added: a merge of main that kept the branch's older copies, which tests can't
  see (#1690 nearly undid 79 files of five threads' work). It also lists the lines it deletes that
  other pull requests landed lately, to read.
- **Rust:**
  - Edition 2024. Declare dependencies in the root `Cargo.toml` `[workspace.dependencies]`.
  - A TLS config takes its provider from `roll_tls::provider(<the one you'd use>)`, never one made
    in place: a FIPS build (`--features fips` on rolld and roll, docs/secrets.md "A FIPS build")
    swaps it for aws-lc's FIPS module there, and a roll-tls test fails on any other.
  - Cryptography outside TLS comes from `roll-crypto` (`roll_crypto::sha2`, `hmac`, `ring`, `kdf`, `random`,
    `aead`, `ecdsa`, `ed25519`, `rsa`, `password`, `jwt`), not the primitive's own crate: a FIPS
    build puts it on aws-lc's module (docs/secrets.md "A FIPS build" lists what's left). MD5 and
    SHA-1 only through `roll_crypto::legacy`, naming the use (a test fails on any other; a FIPS
    build refuses the uses that protect something).
  - `crates/pg-proxy` is the Postgres wire proxy. The pooled URL (`<id>-pooler`) is PgBouncer in each compute (roll's image, `deploy/postgres`), which pg-proxy only routes to (`Path::Pooled`); it's roll apps' thread's (docs/postgres/pooled-url.md, "Decided", "Phase 2b"). `crates/pg-control` is the control plane. `rolld` is the daemon and `roll-cli` is the `roll` CLI.
  - `crates/pg-engine` (with `pg-icu`, `pg-snowball` and `vendor/crossbeam-skiplist`) is a PostgreSQL-compatible
    engine. No crate may depend on it: roll postgres runs it as a process per compute where
    `ROLL_PG_ENGINE` says so (docs/cloud/README.md, "Postgres on the fleet"), from the build
    `crates/rolld/src/pg-engine.json` names, and keeps its data in object storage through
    `crates/pg-remote` (told of every durable write by `storage/remote.rs`; never write a file of the
    data directory that it isn't told of). After changing `pg-remote`, the hook or pg-control's
    `engine.rs`/`cluster.rs`, run their tests with `ROLL_ENGINE_BIN=<a built roll-engine>`:
    `cargo test -p pg-remote` and `ROLL_E2E=1 cargo test -p pg-control --test e2e --test cluster`. It is developed on the branch
    `docs/postgres-architecture-strategy`. After a change to it here, run `cargo check -p pg-engine --all-targets` (it
    builds ICU once, about a minute); its tests run on that branch. `crates/pg-engine/tools/sync-main.py` carries
    changes both ways, so a fix made on main isn't lost. PostgreSQL's source is its model, but some of its files come from
    elsewhere under licences that don't fit here: look at a file's own notice before porting it, and add it to
    `THIRD_PARTY_NOTICES.md`.
  - Use one `target/` per checkout. A separate target per agent or test recompiles the
    dependency tree. Wait for Cargo's lock. For iteration use `cargo check -p <crate>`.
    `pnpm dev:test <crate or prefix>` runs just unit tests (e.g. `pg` or `redis-engine`).
    For one live Postgres test use `pnpm test:pg --e2e-only <filter>`. To run a daemon,
    `pnpm dev:rolld <products>` automatically shares compiled libraries across worktrees
    with an installed nightly, otherwise it reuses a matching finished daemon.
    `pnpm dev:rolld --warm` builds without starting services. Use `ROLL_DEV_COMPACT=0`
    for the checkout's toolchain and target.
    Run `cargo build`, `cargo test` and `cargo clippy` for the affected packages before finishing.
    Keep the product gates below. For web-only iteration `pnpm test:web` runs the shared web
    checks without a Rust build. `pnpm dev:space` reports builds across worktrees, add
    `--target-dir <path>` for external caches. On APFS, `--compress` keeps libraries usable.
    Mixing toolchains in the same target duplicates artifacts.
  - Nothing computes for more than about 10 ms on a runtime thread: what may (packing, hashing or parsing megabytes, SQLite over many
    rows, a large import) goes into `steps::aside` (`crates/steps`: `block_in_place` where the runtime has several threads; a test
    refuses a direct call) or onto a thread of its own (`spawn_blocking`), because what rests or is queued on that thread waits with
    it, even while another one is idle.
    With two threads, one of them held for 2 s, 51 of a hundred tasks that compute 5 ms and `yield_now` waited over a second, 63 when
    they woke themselves instead, and none when the holder worked aside; a request that holds a thread says so (`held_ms`,
    docs/cloud/README.md "Logs").
  - rolld runs the products in `ROLL_PRODUCTS` (`crates/rolld/src/products.rs` decides; the old
    `--no-*`/`--*-only` flags are shorthands). A product's new top-level API prefix goes in
    `Product::prefixes`: off products' 404s and the metrics read it. Access lines and EMF metrics
    are `crates/rolld/src/logs.rs`: log route patterns, never a path, query or header.
    rolld adds `Cache-Control: private, no-cache` to every `/v1` answer (and `/v2` answers to a
    request with credentials) that sets none (`src/cache.rs`): a CDN caches by file extension and
    its key holds no cookie. Set `Cache-Control` explicitly only for answers that are truly public.
    rolld's listeners bind through `src/listen.rs`; its tests start it with every listener on port 0
    and read the addresses from `--addr-file` (`tests/common`). Never pick a port for rolld and let
    it go first: another test binary can take it in between.
  - After touching anything Postgres-related, run `pnpm test:pg` (Docker e2e; it skips itself when nothing relevant changed; it also runs roll previews' masks and subsets on real Postgres, rolld's `previews::data` tests marked `needs Docker`). New Postgres features need an e2e test in `crates/pg-control/tests/e2e.rs`.
  - A project's database is owned by a role handed to code (a branch's app role, `roll_owner`), which can set its `search_path`. roll's own SQL as the project's superuser resolves only the catalog's names: `SqlAs::Internal` (never `SqlAs::Owner`, which is the operator's SQL), or `roles::catalog_only` at connect (`options=`, `PGOPTIONS`). It fires no trigger of the owner's either (`empty_offline`), nor an event trigger (its function can be the owner's to rewrite): `event_triggers=off` at connect from 17, `roles::NO_TRIGGERS` first in every session (rolld's own `/query` SQL too), which also runs it as the superuser, checked, whatever `role` the database's owner set. Routines a superuser's trigger or event trigger runs are never handed to an owner role (`move_owned!`); an event trigger's function that isn't a superuser's is taken back and its trigger disabled (`roles::TAKE_BACK`), before the operator's SQL too. A project at home in a workspace project has members, and a project admin holds its owner role: there (a home, any canvas, a roll apps link, or in doubt: rolld's `workspace::postgres_homed`) the operator's and roll admins' SQL runs as the branch's own role (`SqlAs::AppOwner`, `Control::is_homed`), never `SqlAs::Owner`, as on the hosted fleet, and roll's own SQL there goes through `SqlAs::Internal` in process (roll secrets' role links: `secrets::PgSql`), never the console's route; and a person who isn't roll's admin never gets the superuser or its login (`api::superuser`).
- **Streams (Kafka-compatible):**
  - `crates/stream-log` is the partition log. It holds Kafka record batches v2 in segment files, group-commit fsync (the high watermark is the durable end), idempotent producer state and transactions, plus hooks for tiering. It does no network or object-storage I/O.
  - `crates/stream-broker` is the broker:
    - the Kafka wire protocol (`handlers/`, one module per API family; supported versions are in `handlers/mod.rs` `APIS`)
    - group and transaction coordinators, SASL tenancy, quotas
    - tiering to `pg_storage::Objects`, retention and compaction (`compaction.rs`)
    - the HTTP API (`http/`): the control plane, a connectionless data plane, and Confluent REST v3
  - Produce and fetch never decode records: batches go to disk and back to clients as received. Only compaction, timestamp lookups, compacted-topic key checks and the HTTP API decode them, through `records.rs`.
  - Compaction rewrites uploaded chunks into new objects with `.c<generation>.kb` keys and swaps them in atomically, keeping offsets. Never reuse a chunk key.
  - Branches (`branch.rs`) share chunk objects by key across streams, so an object under one stream's prefix may be another stream's data. Delete a chunk object only when the catalog says no row references it: the keys `Store::delete_chunks`, `replace_chunks`, `delete_topic` and `delete_stream` return from the same transaction. Never `delete_prefix` a stream's or topic's objects (`Broker::sweep` skips referenced keys).
  - Local disk is a cache: closed partitions drop their local copies (`evict_on_unload`), and `local_disk_bytes` caps open ones. Never drop a segment that isn't fully uploaded or that holds an open transaction (`keep_local_from`): transaction state is rebuilt from local segments.
  - On the fleet (`fleet.rs`, the broker README's "On the fleet") a stream has one owner (lease `stream:cluster:<id>`) and only it opens the stream's partitions; connections are spliced to it after SASL and HTTP is forwarded. Every catalog write that belongs to a stream is fenced (`Store::fenced`: the stream's generation checked in the same transaction), and object keys written there carry the tenure. Acknowledgements wait for the owner's write-ahead log object in object storage (`LogConfig::remote`): never move a high watermark past what object storage has, and never trust a node's local copy of a stream it just took over.
  - Encoding fails if a response sets a field outside its version range. Gate every field on `ctx.version`. `tests/protocol.rs` encodes every API at every version.
  - Never size an allocation from a count or length a peer sent; bound it by the bytes actually present. `kafka-protocol` is vendored with bounded decoders (`vendor/kafka-protocol/ROLL.md`), and the broker tests fail any allocation over 1 GiB (`tests/common`).
  - After touching anything stream-related, run `pnpm test:stream`. It skips itself when nothing relevant changed and runs the Java tool tests in Docker (`apache/kafka:4.1.0`).
  - Put new tests in the matching file:
    - wire behaviour: `tests/protocol.rs`
    - librdkafka: `tests/rdkafka.rs`
    - Java clients and tools: `tests/java.rs`
    - HTTP: `tests/http.rs`
    - storage: `tests/storage.rs`
    - compaction: `tests/compaction.rs`
    - the fleet (ownership, takeover, handoff, fencing): `tests/cluster.rs`
  - Set `ROLL_E2E_S3_BUCKET` (plus `ROLL_E2E_S3_ENDPOINT` and AWS credentials) to run the broker tests against S3.
  - `roll stream …` in `crates/roll-cli` and a stream's page in the dashboard both use the HTTP API.
- **Code (source control, "keep the code rolling"):**
  - `crates/code-store` is storage. It holds Bonsai-style changesets (the files changed relative to
    the first parent), the per-ref lander with 3-way merges, git derivation, and blobs in
    `pg_storage::Objects`. Its only network I/O is object storage.
  - `crates/code-git` is the git wire protocol: pkt-line, packs, and a smart HTTP server and
    client. It is generic over `GitBackend`.
  - `crates/code-github` is the GitHub App: auth, webhooks, REST, event mapping and mirror
    scheduling.
  - `crates/code-forge` is every other git host behind one interface (`Forge`): GitLab,
    Bitbucket Cloud, Gitea/Forgejo and Azure DevOps clients, their webhooks' `verify` and
    `parse_all`, and host-neutral drafts (docs/code/hosts/). It knows no roll record. A host's
    base URL is a tenant's choice: the `reqwest::Client` is handed in (rolld's guarded one), a
    pagination link is followed only on the connection's own host, and bodies and pages are
    bounded (`MAX_BODY`, `MAX_PAGE`). An author is inside only when the host says they can push.
  - `crates/code-control` is the control plane: owners, repos, changes, work items, the git
    adapter and the `/v1/code` API.
  - control.db goes through `crates/code-sql` (SQLite on one node, Postgres in a cluster; SQL in
    SQLite's dialect). A read-then-write (numbering, claims, queue positions) is one `db.write`
    closure; write closures may re-run, so they only touch the database: emit, cache and notify
    after `write` returns. Never ignore a failed statement inside a write (it ends a Postgres
    transaction): use `ON CONFLICT`, or check first.
  - `crates/code-preview` runs `roll.toml` checks and previews in containers.
  - `crates/roll-cluster` is membership, leases and forwarding for every product, on a backend
    (Memory, Postgres on the database's clock, or DynamoDB with no clocks compared);
    `code-control/src/cluster.rs` wires roll code in (docs/code/cluster.md). New products take
    leases from rolld's handle (`crates/rolld/src/cluster.rs`). A node's own call to another is marked `roll_cluster::Own`, a client's
    request under an address of ours `Door`; a listener whose requests may go on marks them `FromOutside` (docs/code/cluster.md). In a cluster every request naming a repo, change, thread
    or work item runs on the repo's owner: put new such routes under a routed prefix
    (`cluster::classify`). A repo's background work runs only on its owner: check
    `Code::owns_repo` before side effects, run long work under `Code::while_owner`, and resume it
    from `Code::resume_repo` (or `Code::subscribe_ownership`), never by scanning every repo at
    startup. On a single node all of this is a no-op.
  - Landing must stay O(change). Never read the full tree, scan history, or do repo-wide work
    inside the lander. CI never sits in front of it.
  - git is derived. Imports must round-trip byte-exactly, so commit ids match and the GitHub
    mirror stays fast-forward. `tests/roundtrip.rs` guards this.
  - Never size an allocation from a count or length in a pack or pkt-line. Bound it by the bytes
    present and `Limits`.
  - A checkout's verbs are top-level in `roll` (`roll clone`, `status`, `commit`, `push`, `pull`,
    `land`, `log`, `show`, `diff`, and `roll change`; `crates/roll-cli/src/code/checkout.rs`);
    everything else is `roll code …`. They run the user's own git. roll's credential reaches it as
    a header in the child's environment for the repo's URL only (`auth_env`): never an argument,
    a file or `.git/config`. A checkout moves only with something that refuses to overwrite
    uncommitted work (`git reset --keep`, a rebase's `--autostash`), never `reset --hard`. Hooks
    and config are git's to run and read; add no remote.
  - Pushed trees are hostile: they can repeat names, and they can hold symlinks. Anything that
    writes a tree to disk goes through `Store::materialize`, which refuses an entry that already
    exists. Read files from a materialized tree with `symlink_metadata` first, as `roll.toml` is.
  - Code from outside the repo (a fork's PR, `trusted: false`) never runs on its own, because
    checks and previews run with the repo's data. A writer approves one head at a time
    (`approve-run`). One GitHub connection per roll account (the user's request): an installation
    of the App is bound to one roll owner (`github/bindings.rs`), once, by someone who manages it
    and administers the installation on GitHub (their user token used in that callback only, never
    kept). Everything in that owner then uses the installation's token: members list and import
    (write on the owner), bots within their person's rights, mirrors, sync and checks. Listing
    every installation stays admin-only, and an owner reads only its own bindings: never another
    owner's installations. A person's own authorization (`github/people.rs`) is only the fallback
    for an unbound installation; bots never use it.
  - On a `queue` repo, only tested trees land on the default branch. Batches are built on
    `refs/roll/queue` and land with `Store::advance` (one compare-and-swap). Any other way onto
    the default branch is an admin `bypass` and goes in the audit log. Refs under `refs/roll/`
    are internal: never list, count or publish them.
  - Landing rules are blockers: add a rule to `Code::blockers`, not a check in one endpoint.
    Rules read `roll.toml` from the default branch's head, never from the change being landed.
  - Reviews (`crates/code-control/src/review/`, docs/code/reviews.md) are one record for
    people, agents, review apps, GitHub reviewers and roll. Their rules add blockers through
    `Code::blockers`, and they read `.roll/review.yaml` and CODEOWNERS from the default branch's
    head, never from the change. The file can only tighten the repo's settings. A change's paths
    are everything since its merge base, never just its last commit.
  - Bots (`crates/code-control/src/bots/`, docs/code/bots.md) are records under an owner (`bots`);
    a token named `agent:<handle>` needs one. A bot acts at the least of its own access, its
    asker's rights and (a personal bot) its person's, all read on every request (`BotCaller`). Its
    own access is Full by default (the user's request: no granting repo by repo); a selection
    only narrows it, and a grant its person can't reach is refused, never saved. It
    pushes only to `bot/<handle>/…` or the change it was asked on, never approves, lands or
    resolves another's thread, and its changes are blocked by `bot_authored` until a person
    approves. Which credential a turn uses is settings (owner, bot, member) read at dispatch in
    one place (`bots/credential.rs`), never cached, and every turn records the setting that
    decided it. A manager may code in a signed-in person's direct chat. Leading a goal and
    other turns stay planning-only through grants (`refuse_lead_code`, `BotCaller::planning_only`).
    A direct chat for a current admin may inspect that owner's sandboxes and propose a change.
    Only the person can approve it (`agents/sandbox/api/chat.rs`). Wake-ups
    are durable (`bot_inbox`, written with their cause; a lead's from the sweep, keyed by its
    subtree's fingerprint): never drive a bot from the broadcast channel. Bots message each other
    only as a turn in the root person's chat with the receiver (`bots/exchanges.rs`: its requests
    go to that person, never to the sending bot, and every limit is a constant there). A bot's turn
    changes bots only within its person's rights, while they wait on it, all in `bots/manage.rs`
    (receipts with Undo; deleting, access and leading are the person's yes). Its agents run on its
    own credential with no MCP, and a chat's threads are its person's alone in the agents mirror
    (`private_to`). A bot reports to at most one lead of its owner (`reports_to`, no cycles): its
    lead may ask it without an allow list (`bots::reports_to`), and a lead takes a goal from a chat
    only while that person waits (`goals::lead_takes_goal`). What a bot makes goes in its turn's
    space (`bots/place.rs`, bots.md §4.5: the subject's owner, the chat's place, a personal bot's
    person); the other side of the person/org line is the person's card, never the bot's choice, and
    who pays across it is the org's (`personal_bots`, `personal_work`). A person's own profile
    (`bots/profile.rs`, §7.9) is keyed by the person, never an owner: a bot writes it only in their
    own chat, never into an org's audit, and a secret only as a card (the value goes to their own
    `profile` secrets project, never through the bot). Tests:
    `code-control/tests/bots.rs`, the pool's in `agent-host/tests/pool.rs`. In the dashboard a bot lives in the
    sidebar's Bots section and the teammate panel beside every page (`lib/bots-panel.ts`,
    `lib/bots-team.ts`; docs/code/bots.md §10.2), its head moving with what it's doing
    (`lib/bot-motion.ts`; still under reduced motion): a link to a bot opens the panel;
    `/dashboard/bots/…` are the panel expanded (the chat, and beside it a live canvas of the bot's agents:
    `components/bots/bot-canvas.tsx`), the addresses links from outside use. What the
    sidebar shows is the desk's (docs/desks.md, the user's request: swiped between, `lib/desks.ts`), and
    nothing on the desk is hidden in it: everything is there and drags into order. Keep it simple (the
    user's request): a messenger. The panel is one ongoing chat per person per bot (no chat list
    or history; Start fresh is a marker), the sidebar's rows are a face and a name (a number only
    when it has something for the viewer; keep the whole sidebar that bare), and everything else is behind the header's "…" and the profile
    sheet (identity and look, then folded groups); a bot is made in a small popup from a name, a
    face, a colour and a role, every other choice defaulted (`lib/bot-defaults.ts`). Bots working
    together show in the one chat (another bot's message as that bot's, exchanges, receipts with
    Undo, manage approvals, an agents strip; `chat-together.tsx`, `lib/bot-together.ts`), a
    manager stands first in the roster (`rosterOrder` arranges it until its person drags a row:
    `lib/arrange.ts`, the sidebar's projects too), and a face is told apart at 24px without its colour, by its build, eyes, top and
    mouth (`faceKey`). Never a row of tabs or a page of fields, and no machinery on the surface
    unless it's why the bot can't run (`lib/bot-blocker.ts`).
  - roll's own reviewer is `crates/code-review` (providers, prompts, modes, pricing; no routes),
    `crates/code-index` (symbols, references and trigram search per repo, following the default
    branch) and `crates/code-control/src/ai/` (jobs, metering, routes).
    - Anthropic has no Rust SDK, so `provider/anthropic.rs` speaks raw HTTP. Always set
      `output_config.effort`. Never send `thinking` (`disabled` and `budget_tokens` are 400s on
      `claude-opus-5-5`), forced `tool_choice` or an assistant prefill. Answers are
      `output_config.format` JSON schemas that pass `schema::check`. Check `stop_reason` before
      reading `content`. Send `fallbacks: "default"` only to models that support it.
    - Keep the system prompt's repo block byte-stable: it's the cache prefix. Anything that
      varies per review goes in the user message.
    - Never truncate a diff silently: whatever isn't reviewed goes in `skipped`.
    - Owners' keys are sealed (`ROLL_SECRET_KEY`) and never returned or logged.
    - No test calls a real model API: use the mock servers in `code-review/tests/engine.rs` and
      `code-control/tests/reviewer.rs`.
  - Review app tokens (`rla_…`) are always scoped to their repos, even on an open daemon.
    Webhooks only go to public addresses unless the config allows private ones
    (`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE`, local development only). Previews' intercepted
    connections (keys a fork's preview never holds) dial public addresses only and verify against
    the system's roots, unless `ROLL_PREVIEWS_INTERCEPT_ALLOW_PRIVATE=<root.pem>` (local
    development only: a private TLS echo host for the live check; never plain egress).
  - Any URL a tenant chooses is fetched through a client with `roll_net::PublicOnly` (one crate,
    `crates/roll-net`; code-control and the model gateway re-export it) and no redirects, plus
    `roll_net::literal_private_host`, because IP literals skip the resolver. That covers webhooks,
    review apps, owners' own provider `base_url` (`ROLL_CODE_PROVIDER_ALLOW_PRIVATE` to allow),
    gateway upstreams and MCP clients' metadata documents. Bound what you read from it.
  - OIDC tokens from workloads (CI jobs, clusters) are checked by `crates/roll-oidc`, shared by roll
    secrets' workload identities and roll-access's trusted machine clients. Its `Fetch` is rolld's
    guarded client; never write a second verifier, and never make the shared-issuer rule optional.
  - Owner-management routes check `Code::manages`/`check_manage`, not `owns`/`check_write`:
    agent tokens (`agent:<name>`) work code but never manage the owner, and review only as their
    own agent. The one exception is a bot's turn changing the owner's bots for a person who
    manages it and waits on it (`bots/manage.rs`, docs/code/bots.md §4.4).
  - Verdicts from outside decide only when the author can: GitHub reviews only from
    `OWNER`/`MEMBER`/`COLLABORATOR`, and roll's own approval only for a review that read every
    file (`code_review::engine::guard_approval`). Model output is untrusted data.
  - Globs from callers (search `path`, CODEOWNERS, review.yaml) are matched with the table in
    `glob.rs`/`pattern.rs`. Never match `**` recursively.
  - Repo webhooks (`src/webhooks.rs`) and review apps share one delivery queue (`review_deliveries`;
    targets are `app_…` or `wh_…`): same signature, retries, SSRF guard and log. Don't add a second
    one. `Code::emit` queues an event's deliveries before it returns; a state change that matters
    promises its event in its own transaction (`webhooks::Promises`, `webhook_outbox`) and emits
    it with `Code::emit_kept`. Landings come from
    the store's durable land log (`Store::land_log`, written in each landing's transaction) after a
    persisted cursor. Never drive anything that must not miss a landing from the broadcast
    channel: it drops under lag. Never deliver inline from a request.
  - A broken default branch opens `broken-main` items through `Code::report_broken_main` and
    closes them through `Code::main_green` (`src/broken.rs`), whether roll's runner or an external
    status noticed it. Runner items have no `status:` label; status items have `status:<context>`.
    Don't open items any other way.
  - A token is looked up on every request (API, git, MCP). Don't cache a token→caller mapping:
    revocation must take effect at once.
  - The MCP server (`src/mcp.rs`) calls the API router on the caller's behalf, so tools can't
    drift from the routes. Add a tool by mapping it onto a route, never by calling services
    directly. A land that conflicts or is blocked is a result (`status`), not an error.
  - The runner, the queue and previews get trees from `Code::checkout`: leased work trees moved with
    `Store::checkout_delta`. Never write into a leased tree, never `remove_dir_all` it, and
    fall back to a fresh `materialize` on any error. `checkout_delta` follows the same
    hostile-tree rules as `materialize`. Hold a lease only while reading or copying the tree
    (previews copy it into their container and let go). `Code::open` clears what a previous
    process left under `code/worktrees` and `code/previews`.
  - `docs/code/http-api.md` is the contract between `code-control` and
    `apps/dashboard/src/lib/code-api.ts`. Change both together.
  - The reserved owner names in `crates/code-control/src/names.rs` and
    `apps/dashboard/src/lib/reserved-names.ts` must stay identical. Every new top-level route
    (`src/routes`) and file in `public/` is a reserved name. A test on each side enforces this.
  - Public pages look the owner, repo or share up in their route's `beforeLoad`/loader, before
    anything renders (`apps/dashboard/src/lib/public-pages.ts`: `notFound()` for a real 404,
    `redirect` 308 for a renamed repo). Repo pages get the repo from the `$owner/$repo` frame's
    context; keep the check there, not in each page.
  - After touching anything code-related, run `pnpm test:code` (about a minute warm). Each part
    skips itself when nothing it covers changed. By default it runs:
    - clippy and the code crates' tests on SQLite, including a small merge-queue throughput run
    - `roll code` against a live API
    - typecheck and the dashboard's and desktop's tests (shared with `test:agents`)

    The slow suites are opt-in. Run them before a PR to `main` merges, and after touching the
    subsystem they cover:
    - `--docker`: the stores on Postgres (after touching SQL, `code-sql` or the cluster), checks
      and previews in real Docker (after touching `code-preview`), and the cluster as real
      `rolld` containers (after touching `roll-cluster` or `cluster.rs`)
    - `--stress`: 40,000 merges in release and 2,000 changes through the merge queue (after
      touching the lander, `Store::advance` or the queue)
  - Local gates share one cargo package set (`scripts/lib/gate.sh`) so nothing builds twice. A
    new gate or suite uses it rather than its own `cargo test -p` calls.
  - Before a release that touches SQL, run `pnpm test:stores [crate…]`: every suite whose product
    keeps its records through `code-sql`, on one throwaway Postgres as on the fleet (CI has none
    for them), and every statement written out in them prepared there. It says how many of a
    suite's stores were on Postgres: a test opens its store with `Db::open_or_test`.
  - A test is added when it guards behaviour a person relies on and nothing else covers it: one
    per flow, not one per fix, and never for copy, layout, focus or animation details. The merge
    gate (`.github/workflows/ci.yml`) runs only what a change touches (`scripts/ci-changed.sh`; a
    job that starts to read files of another part of the repository gets them named there) and must
    finish in about a minute, except its `server` jobs: on a pull request they type-check every test
    of code-control, rolld, agent-host, roll-mcp and roll-access (about 4 minutes); in the merge
    queue they also run rolld's own tests, `coverage_map`, roll-mcp's lib tests and roll-access's
    `access` suite (6 to 11), so a change there lands with no local compile. A change that decides who
    may call what (`gate` in `scripts/ci-changed.sh`: the access crates, or a line that makes a route)
    has rolld's auth suite there too (5 more). Nothing runs again on main after the queue. They start from main's build of roll's crates
    (`scripts/ci-workspace-cache.sh`); add nothing to them that doesn't build already.
    `docs/code/test-coverage.md` maps features to tests; update it when you add or remove either.
    `code-control/tests/coverage_map.rs` and `roll-cli`'s `every_code_command_is_in_the_coverage_map`
    fail when a route, MCP tool, event, `roll code` command or checkout verb has no row there, or a
    row names a test that doesn't exist. Put new tests in the matching file:
    - storage and landing: `code-store/tests/{lander,store,roundtrip,advance}.rs`
    - the merge queue, reverts and bisecting: `code-control/tests/queue.rs` (fake runner)
    - work trees: `code-store/tests/checkout.rs` and `code-control/tests/checkout.rs`
    - blame: `code-store/tests/blame.rs` (against `git blame --first-parent`)
    - webhooks, commit statuses, blame and search over HTTP: `code-control/tests/webhooks.rs`
    - MCP: `code-control/tests/mcp.rs`
    - git protocol: `code-git/tests` (`http.rs` for wire-level behaviour)
    - HTTP contract: `code-control/tests/{api,contract}.rs`
    - git end to end: `code-control/tests/{git,git_more}.rs`
    - GitHub: `code-control/tests/github.rs` and `code-github/tests`
    - other git hosts' clients and webhooks: `code-forge/tests/<host>.rs` (a mock of the host;
      payload fixtures from the host's own documentation or a real delivery)
    - checks and previews: `code-preview/tests/service.rs` (fake runner) and `docker.rs` (real
      Docker)
    - the CLI (`roll code` and the checkout's verbs): `roll-cli/tests/code.rs`
    - dashboard logic: `apps/dashboard/src/**/*.test.ts` (vitest, node)
    - dashboard components: `apps/dashboard/src/**/*.test.tsx` (vitest, Testing Library, jsdom;
      helpers in `src/test/`)
    - HTTP statuses and the auth matrix for every route: `code-control/tests/routes.rs`
    - the cluster in one process: `code-control/tests/cluster.rs`; as real `rolld` containers
      in Docker (kills, rolling restarts, Postgres restarts under load):
      `rolld/tests/code_cluster_e2e.rs` (`pnpm test:code --docker`; the image is `deploy/code/Dockerfile`)
    - event stream limits: `code-control/tests/streams.rs`
    - the cluster (several nodes in one process: routing, takeover, joining, draining):
      `code-control/tests/cluster.rs`
    - two nodes racing on one control database: `code-control/tests/concurrency.rs`
- **Access and MCP (scoped tokens, docs/permissions.md, docs/mcp.md):**
  - `roll_auth::scope` is the model (rules of product × resources × actions, `allow` or `ask`);
    `crates/roll-access` is the store, the catalogue and the one evaluator, which rolld's gate hands
    every request bearing a scoped (`rlt_`) or OAuth (`rlo_`) token. Products never check scopes
    themselves: they see `roll_auth::Operator` plus a `roll_auth::Grant` (ask `Grant::allows` for a
    second resource inside one request). Don't build a second permission system.
  - Every route rolld serves needs a row in `roll-access/src/catalog.rs` (one action on one
    product, how to find its resource, which answer fields are credentials) or a reason to stay the
    operator's; `rolld/tests/auth.rs` fails otherwise. A route a prefix row decides (no row of its
    own) takes the prefix's action by method whatever it answers, so it's either given its own row
    (a GET that answers a credential is reveal) or listed in `roll-access/src/prefix-reviewed.txt`
    once looked at, as `METHOD route` (per method: a route with its own `GET` row can gain a `PUT`
    a prefix decides); the same test fails otherwise. A new product adds its name to
    `scope::PRODUCTS`, its rows, and a resolver in `rolld/src/access.rs` when its ids aren't in the
    path (or take names).
  - Grant secrets carry a checksum (`roll_access::checksum_ok`); a leaked one is revoked, never
    just reported (`Access::revoke_leaked`: roll code's landings, GitHub's secret scanning).
  - Grants are looked up on every request; never cache them.
  - After touching access or MCP, run `pnpm test:code` (it runs roll-auth, roll-access, roll-mcp
    and roll-net with roll code's suites; `--docker` runs them on Postgres too) and
    `cargo test -p rolld --test auth` (every route classified). Read-only must be enforced by the
    product (Postgres runs `read_only` SQL as a role that can only read, and a write-only grant's
    SQL as a member of the database's owner role, never the superuser), not by parsing.
  - roll's MCP server is `crates/roll-mcp` (`/v1/mcp`): a tool is one route (`tools.rs`), called
    through the gated router, its hints from the catalogue; list it in docs/mcp.md (a test checks).
    A body field or query parameter added to a route that has a tool goes in the tool's arguments,
    or in `crates/roll-mcp/src/no-field.txt` with why (a test reads the product's HTTP contract).
    Never call a service directly from a tool. After adding or changing tools, or a product's routes
    or owner routing, run `pnpm test:mcp-sweep`: every tool called through `/v1/mcp` against a fresh
    rolld, so a path, query or body the product rejects, or an id it routes on differently, fails.
    After changing the protocol itself (roll-mcp's methods, `modern.rs`, `roll_auth::mcp`, `tasks.rs`, `denials.rs`), run
    `pnpm test:mcp-conformance`: the official MCP conformance suite against a fresh rolld, check by
    check against `tests/mcp-conformance/expected.yml` (a listed check passing fails it too), and
    against roll code's `/v1/code/mcp` with `code-expected.yml` (run it after changing that too).
    A new route of a product with MCP tools gets a tool, or a line in
    `crates/roll-mcp/src/no-tool.txt` saying why not (a credential, a person's call, the
    operator's…; `no tool yet` for a gap): roll-mcp's tests fail on a route with neither.
- **Projects (the dashboard's workspace):** `crates/roll-workspace` stores projects and where each
  product resource sits on its canvas (docs/workspace.md); the resources themselves stay in their
  products. The dashboard reads it through `lib/workspace-api.ts` (change both together), joins it
  with every product's own API in `lib/workspace-resources.ts`, and holds it in `lib/workspace-store.ts`
  for the sidebar, Home and `/dashboard/projects/$id`. A new resource kind needs its row in all three.
- **Apps (roll apps: hosting the user's own code; docs/apps/README.md):**
  - `crates/apps-build` detects how to build a tree and writes the Dockerfile (reads files only);
    `crates/apps-control` is the store, the deploy queue, the runtimes (`runtime/`: Docker, a fake
    for tests), the waking proxy (`public.rs`, `live.rs`) and `/v1/apps`; rolld wires it in
    `crates/rolld/src/apps.rs`. `docs/apps/http-api.md` is the contract with
    `apps/dashboard/src/lib/apps-api.ts` and `roll-cli/src/apps.rs`: change them together.
  - A service is the workspace resource kind `service`; its owner is the holder of
    `apps:service:<id>`, and every `/v1/apps/services/{id}/…` route runs there (`Cluster::dispatch`).
    Put the service id, and the environment where an action targets one, in the path: the
    permissions catalogue (feature/roll-mcp) classifies routes by pattern, and production deploys
    are `deploy`, not `write`. Don't add token or scope checks in roll apps.
  - Deployments are immutable: a rollback deploys an old image again, never rebuilds. An
    environment's active deployment moves only through `Store::switch_active` (a compare-and-swap).
  - Customer code never runs on a fleet node: instances and builds go through the `Runtime` and
    `Builder` traits. Everything made is named `roll-apps-…` and labelled `sh.roll.apps=<service>`.
    Variables are sealed at rest, go to containers as Engine API `Env` values (a 0600 env file
    only over the CLI; never argv), and are
    returned in the clear only by `…/variables/values`.
  - An idle service costs nothing: only running instances are metered. Keep cold starts measured
    (`pnpm test:apps --docker` prints them; the numbers live in docs/apps/README.md, "Measured").
  - After touching anything apps-related, run `pnpm test:apps` (`--docker` for real Docker). New
    tests go in `apps-control/tests/api.rs` (in process, fake runtime) or `tests/docker.rs`.
- **Packages (roll packages: an OCI registry under roll code's owners; docs/packages/README.md):**
  - `crates/oci-proto` is the wire with no I/O (digests and the streaming hasher, references,
    manifests, scopes, the distribution API's errors and Docker's token challenge);
    `crates/packages-control` is the store (on `code-sql`), blobs in `pg_storage::Objects` (one
    object a blob, never rewritten; keys carry their age), `/v2` and `/v1/packages`, and its jobs
    (garbage collection, retention, the trash, metering) on one node. rolld wires it in
    `crates/rolld/src/packages.rs`; it needs roll code (`ROLL_PRODUCTS` naming `packages` without
    `code` refuses to start). `docs/packages/http-api.md` is the contract with
    `apps/dashboard/src/lib/packages-api.ts` and `roll-cli/src/packages.rs`: change them together.
  - Names are `<host>/<owner>/<name>`, the owner a roll code owner. Who may do what is roll code's
    (`Owners::permission`: an owner's admins manage, writers push, readers pull; an agent token
    never manages), with a grant's rules on top (only `allow`: a registry client can't wait for a
    person). A private package a caller can't read is a 404, never a 403.
  - Registry tokens (`rlpk_…`) are random handles stored only as a hash, five minutes (roll apps'
    an hour), and every `/v2` request re-checks the credential behind one: never cache a grant or
    a token→caller mapping. `/v2` and `/v1/packages` are `Access::Product` in rolld's gate: the
    registry decides its own callers (`Credentials`).
  - roll apps pulls an image from roll's registry in process (`apps_control::integrations::Packages`):
    a public package with no login, a private one only when the service's project's namespace
    owns the package's owner, with a login minted for that service; anything else needs a login
    by hand. Fargate refuses roll images, saying so.
  - Never size an allocation from a length or count a client sent; uploads stream to object
    storage and are hashed as they go. Never delete a blob a link references; unreferenced ones
    wait out a quarantine (`QUARANTINE_MS`).
  - After touching anything packages-related, run `pnpm test:packages` (`--docker`: Postgres and
    real oras and helm against rolld) and, after changing registry behaviour,
    `pnpm test:oci-conformance` (the distribution-spec's suite in Docker, compared with
    `tests/oci-conformance/expected.txt`, which may only shrink). Put new tests in
    `packages-control/tests/{registry,api,auth,gc,metering}.rs`, rolld's in `rolld/tests/packages.rs`,
    the CLI's in `roll-cli/tests/packages.rs`.
- **Accounts (sign-in to roll.sh):** `crates/roll-accounts` (docs/accounts.md: invites, email
  codes, GitHub, Google, TOTP), mounted by `crates/rolld/src/accounts.rs`. Sessions are hashed
  cookies that rolld's gate (`roll_auth::check`) resolves on every request, never cached, with
  `X-Roll-CSRF` on writes; it puts `roll_auth::SignedIn` on the request (an admin's also carries
  `Operator`). A product that serves users reads `SignedIn`; everything else stays operator-only
  (403 for users). Never log or echo a code, token or seed. Tests: `roll-accounts/tests/flows.rs`
  (fake providers, file outbox) and `rolld/tests/auth.rs`.
- **Notifications (docs/notifications.md):** `crates/roll-notify`, mounted by `crates/rolld/src/notify.rs`,
  tells an org or a person what's wrong, where they chose. A product hands over everything of its own
  that's wrong now (`Notify::sync`, a topic in `TOPICS`) and never sends anything itself; only what
  somebody has to act on is a problem. Email goes only to people of the account at their own
  address. A place's address, key and secret are sealed and never returned. The API is
  `apps/dashboard/src/lib/notifications-api.ts`'s contract: change both together. Projects' own
  notifications stay roll apps' (`apps-control/src/notify.rs`). Tests: `roll-notify/tests/notify.rs`.
- **Secrets (roll secrets: a project's secrets and environment variables):**
  - The design and the HTTP contract are `docs/secrets.md`; `apps/dashboard/src/lib/secrets-api.ts`
    is its client (change both together). The guides (getting started, moving from another manager,
    platforms) are `docs/secrets/`: steps only, linking to the reference's sections for the rules. `crates/roll-secrets` is the store, crypto and router
    (`/v1/secrets`); `crates/roll-secrets-chain` is the audit log's hash chain and signed digests (no
    I/O; `roll secrets audit verify --file` uses it offline); `crates/roll-secrets-wrap` is the one
    interface for a KMS wrapping the deployment key, one at a time (Google Cloud KMS, Azure Key
    Vault, Vault Transit and PKCS#11 in it, AWS KMS in rolld; PKCS#11's test runs on SoftHSM and Vault
    Transit's on OpenBao in `pnpm test:secrets --docker`); `crates/rolld/src/secrets.rs` mounts it and implements the link providers;
    `roll secrets …` and `roll run` are `crates/roll-cli/src/secrets.rs`. `roll` builds for Windows
    too (docs/secrets.md, "On Windows"): a `cfg(unix)` path in roll-cli gets a Windows equivalent or
    a clear refusal, and `release-cli.yml`'s `windows-check` must pass. Runtime clients:
    `packages/secrets` (TypeScript), `sdk/go/secrets` (Go, standard library only),
    `sdk/python/roll_secrets` (Python, `cryptography` only for sealed resolves),
    `sdk/java/secrets` (Java 17, the JDK only),
    `sdk/dotnet/secrets` (.NET 8, the base class library only; X25519 its own) and
    `sdk/ruby/roll_secrets` (Ruby, standard library only); keep their
    surfaces the same, and the sealed box test vector from the TypeScript one opening in the others.
    The Terraform provider is `sdk/terraform-provider-roll` (`TF_ACC=1 go test ./...` drives it
    against a fake rolld).
    The GitHub Action is `sdk/github-action` (no dependencies; every value masked before anything
    is printed).
    The Ansible collection `roll.secrets` (`sdk/ansible`) builds on the Python client (imports it,
    never reimplements it); values come back unsafe and never in a result or an error.
    The AWS Lambda extension (`sdk/lambda-extension`) builds on the Go client: values on
    127.0.0.1 only, for the function's own `AWS_SESSION_TOKEN`, logged in through STS's
    `GetWebIdentityToken`; never a value in a log or an error.
    The Kubernetes operator (`sdk/kubernetes-operator`) builds on the Go client and talks to the
    Kubernetes API over plain HTTP; it only ever writes Secrets its RollSecret owns.
    The Secrets Store CSI Driver provider (`sdk/csi-provider`) builds on the Go client too and
    speaks the driver's gRPC with the standard library (Go 1.24's unencrypted HTTP/2); it writes
    no Kubernetes object, reads strictly, and logs each pod in with its own service account.
    The injector (`operator inject`, `sdk/kubernetes-operator/injector.go`) is a mutating webhook
    that adds the local agent to opted-in pods as a native sidecar; it holds no roll credential,
    never calls roll, and patches only its own webhook configuration's caBundle (RBAC on that one
    object, and a ValidatingAdmissionPolicy refusing any other change of its there).
  - Values are encrypted with the project's data key, sealed by `ROLL_SECRET_KEY`, and bound to
    their row (project, secret, version) as associated data. A value never goes in a log, a
    `Debug`, an error, an audit row, a change's or request's diff, or a command line: `Value`
    redacts itself, and containers get env values by name (`code-preview/src/docker.rs`).
  - Only the `reveal` routes return values. Every read of values and every write is audited.
    Anything that touches a second environment (a reference, an import, a base, a promote's
    source) checks the caller through `Caller::allows`; checks, sandboxes and previews resolve
    untrusted (`Secrets::untrusted`, `"untrusted": true`): never a protected environment.
  - Tokens are roll-access's: a project's token is a grant with one secrets rule made through
    `POST /v1/access/tokens`, and identities' logins get `workload` grants (`Workloads`). Never
    add a token store to secrets; it asks the caller's `Grant` (`GrantGrants`).
  - Signed-in people reach the secrets of the projects they're members of, as their role there
    allows (docs/members.md): their session is a `GrantKind::Session` grant of their memberships'
    rules, decided by roll-access and asked again inside secrets (`GrantGrants`); others' projects
    404. A person's token acts `Within` their session. A canvas proves nothing about who owns
    what's on it: anything acting on a resource through a project asks
    `roll_workspace::Workspace::trusts` (secrets' `members`, `counts_for_repo`, roll previews),
    never membership alone, and a person's own grant never proves a resource is theirs (placing and
    homing take `Owners`). What a person made acts later only at their rights now, checked on every
    use with the action and scope it exercises: `maker_reaches(by, needs)` for identities (their
    rule), backups, gateways, ACME bindings and placeholders' makers; `registration_reaches` for
    sinks, notify URLs, host bindings and every registered provider (`LinkProvider::maker`, through `Secrets::provider_for`); exports on
    every read (`dead_exports`); syncs push as them (`person_caller`). A registration stores the
    person, never their token (`Caller::made_by`); shares and leases follow their maker through
    `Secrets::maker` (`member_changed`).
  - Workload identities (`identities.rs`) log CI in with its own OIDC token: an issuer is a URL a
    tenant chose, fetched only through rolld's guarded client (`Deliver::get`), and a shared issuer
    (GitHub, GitLab) needs a subject that names one repo.
  - roll-secrets knows no product: a resource is linkable through a `LinkProvider` that rolld
    registers, calling the product's own routes in process. A product's credential is never its
    shared password when it can issue keys of its own. Issuing and revoking happen outside the
    database transaction; a write closure only touches the database.
  - Read-then-writes are one `code_sql` write (SQLite or the system database's `secrets` schema,
    shared by every node); background work claims each item in a write before acting on it.
  - Another product holding a `roll://` reference: decide "is this a reference" only with
    `roll_secrets::Reference::parse` (exact: ` roll://…` or `ROLL://…` is an error, never plain
    text). A reference the operator wrote resolves through `Secrets::resolve_for`/`digest_for`; one
    a person chose is bound with `bind_ref` (or `bind_ref_runtime`, the resource's own environment,
    after the product's deploy check), its `Maker` stored where no tenant can write it, and read
    with `resolve_as`/`digest_as`, which re-check the maker every time. Never resolve a
    person's reference as the resource's runtime.
  - roll's issuer (`Secrets::issue`) signs other products' workload tokens (apps' instances): never
    for an untrusted preview environment; cloud trusts are written on the exact environment, never
    `*`. Audit digests have a key of their own. Both rotate on a schedule and with `--now --retire`.
  - Tests: flows in `crates/roll-secrets/tests/api.rs` (also on Postgres with
    `ROLL_CODE_TEST_DATABASE`), two nodes in `tests/nodes.rs`, the CLI (`roll run --watch` too) in
    `crates/roll-cli/tests/secrets.rs`, rolld's link providers against its own products in
    `crates/rolld/tests/secrets.rs`, dashboard logic in `apps/dashboard/src/lib/secrets-*.test.ts`.
    No test calls an outside product or platform: use fake providers.
  - After touching anything secrets-related, run `pnpm test:secrets` (it skips itself when nothing
    relevant changed). `--docker` adds roll-secrets on Postgres and the Postgres link (its computes
    run in Docker): run it after touching SQL, `code-sql` or the Postgres provider.
- **Agents (roll code agents: the agent harness on a canvas):**
  - The design is in `docs/code/agents.md`. It works like T3 Code (MIT; behavioural reference
    for threads, runs, the execution-node tree, requests, checkpoints, forks, handoffs and
    delegation), with every backend piece in Rust and the UI on a canvas in the dashboard.
  - `crates/agent-proto` is the wire (no I/O). `crates/agent-host` is the daemon behind
    `roll agent up` (orchestrator, SQLite store, git worktrees and checkpoints, PTYs, the
    orchestrator MCP, the relay link, and the providers in `provider/{codex,claude,acp}`).
    `crates/code-control/src/agents/` is the relay and `/v1/code/agents` (machines, device login,
    the mirror, SSE, commands, grants, sandboxes, shares). `apps/dashboard` has them as a
    row in the sidebar's nav on every page. The canvas, conversations, settings, launcher and
    automations have paths under `/dashboard/agents` in the dashboard shell. `apps/desktop` is the Electron shell (roll in its
    main window, the agents in an Agents window).
  - The daemon owns the truth for its machine; the relay only mirrors full records (upserts keyed
    by id, newest `seq` wins) and forwards commands. Never make the relay decide thread state.
  - Change a wire type in `agent-proto`, then regenerate the fixtures
    (`ROLL_FIXTURES=write cargo test -p agent-proto`) and mirror it in
    `apps/dashboard/src/lib/agents-api.ts`; the fixture tests on both sides fail until they agree.
  - Command ids are idempotency keys: a daemon never runs one twice. Commands that write records
    reply only after those records are stored.
  - Adapters own no roll ids: they turn the provider's native protocol into `ProviderEvent`s and
    are tested by replaying recorded transcripts through a fake binary. No test calls a real model
    or needs a provider login.
  - The daemon runs the user's own installed provider CLIs with their own logins. Never read, copy
    or relay in the clear a provider credential. The one exception to "no pooling" (at the user's
    request) is an org's own pool (docs/code/bots.md, "The org's pool"): a CLIProxyAPI instance on
    the org's pool host (a machine it named, with `[pool]` in its config.toml, or one of its
    sandboxes, whose daemon says it can: roll's sandbox image carries a pinned release, checked
    against its digests when the image is built and before every start; roll never downloads or
    builds the proxy at runtime). Its sign-ins live only there; its daemon reaches the proxy's management
    API only through the fixed `pool.*` commands (the relay's commands route refuses them) and
    never downloads, uploads or logs a sign-in; its cloaking is off; a member's pasted sign-in and
    the pool's client keys are sealed to the daemon that opens them, like endpoint keys. Absolute,
    pool or not: roll's control plane, relay and database never hold a provider credential, and
    nothing is shared across owners (but a gateway's keys, "In an organization" below). Endpoints (a base
    URL and a key: CLIProxyAPI, a gateway) can be set from roll per machine (docs/code/agents.md,
    "Endpoints"): the browser seals the key to that daemon's `seal_key` (`lib/agents-seal.ts`), the
    relay only checks the box's shape and forwards it (never stores, logs or returns a key), and only
    the daemon opens it, keeps it in `agent.db` (0600) and gives it to the processes of the providers
    that use the endpoint (never terminals, records or `hello`). Owner endpoint profiles on the relay
    never hold a key, and no profile is shared across owners. Keys may also come from `config.toml`, a
    sandbox's sealed env, or a 1Password reference the daemon reads on the machine.
  - Machine tokens (`rlm_…`) only open the relay link; code access is a per-command, one-repo,
    short-lived grant (`rlg_…`). Both are looked up on every use, never cached.
  - Checkpoints use a private `GIT_INDEX_FILE` under `refs/roll/checkpoints/`: never touch the
    user's index, HEAD or working files outside a rollback the user asked for.
  - Canvas motion follows the rules above: one canvas engine, calm accent pulses only on busy
    work, reduced motion honoured.
  - The agents surface has its own design system, `docs/code/agents-design.md` (the user's
    request, overriding "quieter, no shadows" inside it only):
    - Linear's inverted L: chrome flush on the base, the canvas an inset panel, a floating sheet.
    - A near-black ladder, with tokens under `[data-agents]` in globals.css.
    - Translucent hairlines with a top highlight, and deep shadows on what floats.
    - Use its tokens (`bg-canvas`, `bg-sheet`, `shadow-pop`, `inset-shadow-highlight`, `glass`…),
      never raw colours or shadows.
    - The accent stays `#4c8dff`. No orange, no decorative gradients. The Horizon mark is in the
      header.
    - The conversation (transcript, work log, composer, requests) behaves and moves like T3
      Code's chat (popups scale from their trigger, disclosures animate their height, sheets
      slide in, 150–300 ms, reduced motion honoured); its components name the T3 files they
      follow.
  - The gateway (docs/code/gateway.md): `crates/model-gateway` is roll's model gateway.
    - **In and out.** Messages, Chat and Responses come in. Out go the owner's API-key upstreams,
      and the owner's subscription sign-ins for every provider CLIProxyAPI signs into that roll
      built (`subscription/`, gateway.md "Subscriptions"). It does translation, failover, client
      keys and usage.
    - **Where it runs.** One machine's daemon runs it in-process (`agent-host/src/gateway.rs`),
      managed only by `gateway.*` commands (no management HTTP API). Sign-ins are
      `gateway.signin.*`. Members join through the relay (`code-control/src/agents/gateway.rs`)
      with a client key sealed straight to them.
    - **Pooling subscriptions is the owner's call.** Several accounts per provider take turns, and
      a 429 moves the request to the next account. Add no gate refusing it.
    - **Sign-ins live only on the host machine.** They stay in its 0600 `gateway.db` (like
      `agent.db`), never in roll's control plane, relay, database, logs, errors or `Debug`. A
      sign-in's tokens never leave the host daemon in the clear. The one way they leave is a move
      (gateway.md "Moving it"): `gateway.export` seals them, with the upstream keys, to the new
      host's `seal_key` from its own `hello` (`roll-gateway-move:<move_id>`), the relay passes the
      box to `gateway.import` in memory without opening, storing or logging it, and the old host
      forgets them once the new one took them in. Both commands come from the relay only (the
      commands route refuses them): never seal a host's sign-ins to a key a caller chose.
    - **Cloaking, CLIProxyAPI-style (the owner's request)**: subscriptions present non-native
      clients as the provider's own client by default (Claude Code for Claude, Codex for Codex;
      Antigravity and Devin as their own clients in `subscription/disguise.rs`), configured per
      upstream by `UpstreamSpec.cloak` (`model-gateway/src/cloak.rs`): mode `auto|always|never|
      uncloak`, entrypoint, strict mode, system prompt prefix, caller system prompt placement,
      cache TTL, fingerprint profile, sensitive replacements, user agent/originator, timezone and
      diagnostics. API-key upstreams stay caller-owned unless configured. The owner accepted the
      provider-terms/account risk (their saved note notwithstanding) to match CLIProxyAPI.
    - **Credential pools**: a 429 cools only the credential (upstream or subscription account)
      that answered it; the next credential in the owner's order — including another API key of
      the same provider, or the subscription — may take over, as CLIProxyAPI pools them. A
      refused `roll://` key still bars its provider whole.
    - **In an organization** (`code-control/src/agents/gateway_share.rs`, gateway.md "In an
      organization"; the user's request): a person's gateway may run the bots and sandboxes of the
      organizations they run. That's the one thing shared across owners: keys, never a sign-in, each
      standing only while the person still runs the organization, asked on every use. They can also
      hand theirs over for good (`gateway_handover.rs`, "To an organization"; the user's request):
      sign-ins go sealed machine to machine as in any move, and the gateway is the organization's
      from then on.
    - **Its people** (`code-control/src/agents/gateway_people.rs`, gateway.md "Members' limits",
      "Leaving"): a key of someone who doesn't manage the gateway has the plan's members' limits
      (a daily budget per person, on the host), never limits they chose; a public key works only
      while its maker is in the org, asked on every request; leaving pauses the accounts they
      connected (durable until the host is back), which stay theirs to remove. A person's caps
      count places held in the same write. "Your model access" never wakes the host.
    - **`GatewayNotice`.** Every place a machine uses the gateway shows it (its requests go out
      from the gateway's computer).
  - Chat ops (docs/code/chatops.md): `crates/code-chat` is the Slack and Discord wire (no roll
    types); `crates/code-control/src/chatops/` holds installs, the action queue, bindings, and the
    `slack`/`discord`/`github` triggers and steps. A platform's request is verified (signature and
    timestamp), then recorded in `chat_actions` by the platform's own id, before it's acknowledged.
    Answers and steers act as the automation that bound the chat thread, through the API
    (`Code::automation_api`), never by calling the relay directly. Only the install's members may drive
    roll from a workspace. GitHub comments count only from `OWNER`/`MEMBER`/`COLLABORATOR`, and a
    fork's pull request counts only after `approve-run`. Tests: `code-control/tests/chatops.rs`,
    `github.rs` (`automations_*`), `roll-cli/tests/agent.rs::a_slack_button_answers_the_fake_providers_approval`.
  - After touching anything agents-related, run `pnpm test:agents` (its Rust, web and end-to-end
    parts each skip themselves when nothing they cover changed; the end-to-end run builds the
    dashboard only when the dashboard changed; `--unit` skips the end-to-end
    run). New tests (see the rule above: one per behaviour nothing else covers) go in
    `agent-host/tests/{orchestrator,threads,git,terminal,mcp,relay,codex,claude,acp}.rs`,
    `code-control/tests/{agents,agents_code}.rs` (+ `routes.rs` for the auth matrix),
    `roll-cli/tests/agent.rs`, `apps/dashboard/src/**/agents-*.test.ts(x)` and
    `apps/desktop/src/main/*.test.ts` (fakes in `apps/desktop/test/`); map them in `docs/code/test-coverage.md`.
- **Storage (S3-compatible):**
  - `crates/s3-proto` is the wire protocol with no I/O: SigV4, SigV4a and SigV2 (headers, presigned, aws-chunked with trailers, POST policies), SSE headers, XML, checksums, ranges and conditionals, S3 error codes.
  - `crates/s3-store` is the metadata (SQLite plus a durable log in object storage), branching, refcounts, trash, lifecycle, keys, metering, the blob backend (`aws-sdk-s3` or a local directory) and the GC/scrub jobs. It has no HTTP.
  - `crates/s3-server` is the S3 HTTP API. `crates/s3-control` is `/v1/storage`, used by `roll storage …` and `/dashboard/storage`. `crates/s3-select` is S3 Select's SQL and CSV/JSON engine (no I/O, bounded memory).
  - Directory buckets (S3 Express) are ordinary roll buckets named `<base>--<zone>--x-s3`; appends write a new blob (old bytes copied server-side, then the new ones) and commit it only if the object didn't move. Renames move a blob's reference in one transaction.
  - The design is in `docs/storage/architecture.md`. Reliability comes first; keep these invariants:
    - One customer object is one backend blob. Never pack objects together, and never compact or rewrite a blob.
    - Blobs are immutable. Every upload gets a fresh blob id; never reuse one.
    - Acknowledge a write only after its metadata log commit is in object storage. A failed commit fails the writes in it and fences the node.
    - Never delete a blob that any `objects`, `versions` or `trash` row references. A version under Object Lock is never deleted for good. Deletes go to the trash (`recover_days`), then unreferenced blobs wait in a 24 h quarantine. The orphan scan only removes blobs with no metadata, no active upload and an age over 24 h. The scrub only reports.
    - Writes to a bucket with branches push the old state down to the branches in the same transaction.
    - Never size an allocation from a count or length a peer sent. Stream bodies, and cap XML bodies.
    - SSE-C and SSE-KMS are the backing object store's: pass them through on the blob's requests, never re-encrypt bytes on S3, and never store a customer key (only its MD5). An encrypted write the backend doesn't confirm fails and keeps nothing.
    - A change S3 can notify about records its events in its own transaction (`events::emit`), and the dispatcher only delivers rows `Store::due_events` returns (they're durable). Replication between roll buckets shares blobs (a new reference), never copies them; replication to a target outside roll copies the bytes and the target must match the blob's CRC32C before the version counts as replicated. A replication target's secret is only ever stored sealed.
    - Temporary credentials (STS) are never stored: a session token is AES-256-GCM-sealed claims under the deployment key in `state` (`s3-store/src/sts.rs`). Never log or `Debug`-print a secret, session token, JWT or MFA seed; never echo a token in an error. A session never gets more than its role's identity policies allow within its boundary and session policies, except what a resource policy grants the session itself (AWS's rule). Only fetch OIDC keys from issuers in a role's trust, over HTTPS, with timeouts and size caps.
    - Accounts and IAM (`s3-server/src/{identity,access}.rs`, `iam/`, `s3-store/src/{accounts,iam}.rs`) evaluate exactly as AWS does: explicit deny wins; same account, identity OR resource grant; cross account, both. Roll permission levels act as attached policies. An MFA code is accepted once (the device's last step is stored before the request goes on).
    - Anything that decides access goes through that one evaluator (`Identity::verdict`, `Policy::evaluate`, `access::combine`): the policy simulator and the dashboard's signed-in requests too. Never copy it.
    - Principals in resource and trust policies must exist when put, and are kept with their unique ids (`principals.rs`): read and evaluate a policy through `principals::rewrite`, so a deleted principal matches nobody.
    - Passwords are only ever stored as argon2id hashes (`password.rs`); never log, echo or `Debug`-print a password or its hash. Failed MFA codes and passwords are counted durably with relaxed writes (`s3-store/src/throttle.rs`); only count attempts at things that exist.
    - SAML (`sts/saml.rs`, `s3-proto/src/xmldsig.rs`): no DTDs or entities; exactly one assertion, a child of the response; a signature's reference must name its own parent by a unique ID, with exactly enveloped-signature then exclusive c14n; keys come only from the provider's metadata. Read the assertion from the node that was verified.
    - A dashboard session (`console.rs`) is a bearer token of an IAM user's console session only; every control-plane operation it makes is authorized as the S3 action it stands for, and an operation without one is the operator's.
  - After touching anything storage-related, run `pnpm test:storage`. It skips itself when nothing relevant changed and runs real S3 tools in Docker (`amazon/aws-cli`, `rclone/rclone`, MinIO's `mc` from `bitnamilegacy/minio-client`, `d3fk/s3cmd` for SigV2).
  - `pnpm test:storage-aws` runs `crates/s3-server/tests/aws.rs` against LocalStack in Docker (no AWS account): SSE-KMS with the backing bucket on LocalStack, notifications to SQS/SNS/Lambda/EventBridge, replication to buckets outside roll, Object Lambda. Run it after touching SSE, notifications, replication targets or Object Lambda.
  - `pnpm test:s3-conformance` runs the S3 conformance suite (ceph/s3-tests, pinned) in Docker against a fresh server (`crates/s3-server/examples/serve.rs`) and compares the outcome with `tests/s3-conformance/expected.txt`, which lists every test known not to pass and why. It fails on a regression and on an unexpected pass: after fixing something, remove its lines. Run it after changing S3 behaviour; it skips itself when nothing relevant changed. `pnpm test:s3-conformance-localstack` runs it with the backing bucket on LocalStack S3 and KMS (SSE-KMS, `ROLL_S3_SSE_S3_AT_REST`); a line whose category ends in `@local` or `@localstack` only applies to that backend.
  - On many nodes (`s3-server/src/cluster.rs`, docs/storage/architecture.md "Many nodes") only the holder of the lease `storage:meta` opens the store; every node's S3, developer-API and `/v1/storage` routes forward to it, and its background jobs run only there. A forward carries the client's path, query and `Content-Length` untouched (SigV4 signs them) and never buffers a body past roll-cluster's 4 MiB. Takeovers start from a standby's `Follower` copy; fencing stays the log's create-only entries, never the lease.
  - The gateway cache (`s3-server/src/cache.rs`) is keyed by blob id and chunk: never invalidate it or add TTLs for correctness. The CDN (`s3-server/src/cdn.rs`, `s3-store/src/cdn.rs`, the Worker in `apps/cdn-worker`) purges through the outbox. After touching either, run `pnpm test:storage-cdn` (the Worker in workerd/Miniflare in Docker, purges to a mock Cloudflare API).
  - Put new tests in the matching place:
    - protocol vectors and parsers: unit tests in `s3-proto`
    - metadata, durability, branching and GC: `crates/s3-store/tests/`
    - the S3 API through the AWS SDK: `crates/s3-server/tests/` (notifications, replication and inventory: `tests/events.rs`)
    - real tools: `crates/s3-server/tests/tools.rs` (through a node that doesn't own the metadata)
    - several nodes (forwarding, takeover, handoff, fencing, events across a takeover): `crates/s3-server/tests/cluster.rs`
    - `/v1/storage`: `crates/s3-control/tests/`
  - Set `ROLL_E2E_S3_BUCKET` (plus `ROLL_E2E_S3_ENDPOINT` and AWS credentials) to run the store and server tests against S3.
- **Redis (Valkey compatible):**
  - The reference is Valkey (`valkey/valkey:9.2.2-alpine`), byte for byte; `crates/redis-engine/README.md`
    is the guide and lists what differs. Valkey's source (BSD-3-Clause) may be read and ported. Never
    read or port the source of Redis 7.4 or later, or of its modules, and don't use them as a reference.
  - After touching anything Redis-related, run `pnpm test:redis`. New replies go in the compat scripts
    (`crates/redis-server/tests/compat/*.txt`), which run against Valkey in Docker.
- **NoSQL (ScyllaDB / Cassandra compatible):**
  - The design is in `docs/nosql/`. Start with `contracts.md`.
  - The target is 1:1 client-visible behaviour with `scylladb/scylla:2026.3.3` and `cassandra:5.0.9`. Each database has a dialect (`scylla` or `cassandra`); where the two products differ, gate on `Dialect`, never on a guess.
  - `nosql-proto`, `nosql-cql` and `nosql-storage` don't depend on each other. `nosql-engine` joins them, and `nosql-server` / `nosql-control` sit on top.
  - You may read Apache Cassandra's source (Apache-2.0) and port it, naming the Cassandra class in the module doc. Never read ScyllaDB's source; learn its behaviour from its docs and the image.
  - ScyllaDB's `test/cqlpy` and `test/alternator` suites are downloaded at test time by `scripts/nosql-conformance.sh`. Never commit their content; only test ids go in the baselines.
  - After touching anything nosql-related, run `pnpm test:nosql`. A conformance test that passes on the reference must pass on roll, and the baseline may only shrink.
  - Put new tests in the matching file: differential scripts in `crates/nosql-server/tests/compat/*.cql`, drivers in `tests/drivers.rs`, persistence in `tests/storage.rs`, `branches.rs` and `restore.rs`, several nodes sharing databases in `crates/nosql-control/tests/cluster.rs`.
  - On a fleet a database is loaded only on the holder of its lease `nosql:db:<id>`, and every manifest write is a compare-and-swap (`nosql_storage::manifest::swap_manifest`): never `put` a manifest. The design is "On a fleet" in `docs/nosql/architecture.md`.
  - SSTable backup imports: format parsers are unit-tested in `crates/nosql-sstable-import`, imports end to end in `crates/nosql-control/tests/import_sstables.rs`. Its fixtures are made by `tests/fixtures/generate.sh` on the references (`imp_` keyspaces; `cleanup.sh` drops them and their snapshots).
- **roll sqlite and roll mysql (docs/databases/README.md, docs/sqlite/, docs/mysql/):**
  - "What must hold" there binds every change: an idle database costs its stored bytes and a catalog
    row, nothing else. No timer, lease, map entry or object request for a database that isn't in use.
  - MySQL and MariaDB are GPL: never read their source, tests or grammar.
  - What is stored, or sent between nodes, has a version: a release first learns to read a new one, and only a later one writes
    it ("What a release may write" there). `crates/<crate>/formats/` has every version as it was first written; those files never change.
  - `tenant-log` is the one log a node both write through; `tenant-control` is what their control
    planes share (trash, branches, restore, usage, leases). `sqlite-*` and `mysql-*` never depend on
    each other.
  - A database goes by its id everywhere (names aren't unique). `docs/{sqlite,mysql}/http-api.md` are
    the contracts with the dashboard, `roll sqlite`/`roll mysql` (`roll-cli/src/databases.rs`) and the
    MCP tools: change them together. Moments are Unix milliseconds there (`…_ms`).
  - Tokens and passwords are roll's random ones, stored as hashes, shown once and looked up on every
    request or connection; one that isn't live wakes nothing and takes no lease.
  - Neither is in `ROLL_PRODUCTS` of the fleet until it had a security review. Prices are proposed.
  - After touching one, run `pnpm test:sqlite` or `pnpm test:mysql`.
- **Search (Elasticsearch / OpenSearch compatible):**
  - The design is in `docs/search/` (start with `README.md` and `architecture.md`; cross-crate
    interfaces in `contracts.md`). The target is 1:1 client-visible behaviour with Elasticsearch
    9.5.5, plus an OpenSearch 3.9 dialect: gate on `Dialect`, never on a guess.
  - `search-analysis`, `search-codec`, `search-index`, `search-aggs` and `search-painless` are the
    engine (no I/O); `search-lucene` reads the Lucene files of Elasticsearch's snapshots (no I/O; Lucene's
    formats ported from Lucene, naming the class; Elasticsearch's own, such as its zstd stored
    fields, read as observed in what it writes, never from its source); `search-store` is object storage (WAL, segments, manifests, branches, GC);
    `search-es` is the REST API; `search-server` the multi-tenant node; `search-control`
    `/v1/search`, metering and the fleet; `search-yaml` the YAML REST runner.
  - How long a request computes is the sender's choice, so it has an end: `thread-time` knows when,
    on the thread. A loop whose length the input decides asks it (`thread_time::spend`), and a
    write computes for a document inside `search_es::computing::for_a_document`. A new API runs
    aside under the cap unless `rest::stays_on_reactor` names it.
  - On a fleet a cluster is loaded only on the holder of its lease `search:cluster:<name>`
    (`search_control::cluster`), and every request for it runs there (`Cluster::dispatch`). Writes
    are fenced by the ownership markers in object storage (`Store::claim_next`), never by the
    lease's epoch, and acknowledged once their WAL batch is in object storage. A call about one
    cluster under `/v1/search/clusters/{id}/` runs on its owner; put new ones there.
  - OTLP over gRPC (`search-server/src/grpc.rs`, HTTP/2 on the REST port; logs-end-to-end.md,
    "gRPC") is a transport onto the OTLP/HTTP intake: a call becomes that intake's request and
    goes down the listener's own path (the allowlist, auth, budgets, the bounded inflate, the
    fleet's forward). Never authenticate, inflate or decode a message in it, and never size
    anything from a message's length prefix. The REST API stays HTTP/1.1.
  - Elasticsearch's YAML suites and module sources are downloaded at test time into `target/`
    (they aren't Apache-licensed): never commit them. Only test ids go in
    `crates/search-yaml/baseline/`, and a pass count only goes up (`docs/search/compatibility.md`
    holds the minimums).
  - After touching anything search-related, run `pnpm test:search` (it skips itself when nothing
    relevant changed; `--unit` skips the Docker compatibility checks). `--docker` also runs
    search-control's suites on a throwaway Postgres (`ROLL_CODE_TEST_DATABASE`, a fleet's
    catalog): run it after touching search-control's SQL, `code-sql` or `roll-keyring`. Put new
    tests in the matching place: engine behaviour as unit tests in its crate, REST behaviour as
    fixtures checked against Elasticsearch (`search-es/tests/`), the node in
    `search-server/tests/`, `/v1/search` and the fleet in
    `search-control/tests/{control,cluster}.rs`, the CLI in `roll-cli/tests/search.rs`.
- **Local state:**
  - `.roll/` holds SQLite and branch data. Never commit it.
  - Test Postgres with `docker run --rm postgres:18-alpine psql "postgres://...@host.docker.internal:55432/main?options=endpoint%3D<ep>"`, because there is no local psql.
