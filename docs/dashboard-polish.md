# Dashboard polish

The user's notes on the dashboard (2026-11-28): the loading "sometimes just appears", the project
page "could be more clean", and the New agent popup "can look better". This file holds how each is
done now, so other pages follow the same rules, and a ranked list of what's still to do (the last section).

## Loading

### What was wrong (current main, 2026-11-28)

These were recorded as frame sequences on a local rolld with fixture projects, with the API
answering normally and with every call held back by 1.5 s:

- **No feedback on a click.** When a page's code or data took a while, the old page stayed on
  screen with nothing showing that the click registered. Then the new page appeared all at once.
  Under load this lasted up to 4 s in development.
- **Blank frames.** On a first load the project page was an empty panel with no header until the
  workspace loaded. The secrets page body was blank until its environments arrived. The sidebar
  had no project rows.
- **Text placeholders.** About 100 places said "Loading…" or "Connecting to rolld…" in a shimmer,
  each in its own spot and size, and the content then replaced them in one frame.
- **Layout shift.** Home's "Secrets to fix" and "Recently deleted" arrived after the page showed
  and pushed the month's spend down.
- **Misleading values.** Home showed `$0.00` and `0 projects` while loading, and the sidebar
  showed `—`.

### The system (`apps/dashboard/src/components/loading.tsx`, `nav-progress.tsx`)

- **Navigations** keep the current page on screen. If a navigation is still pending after 150 ms:
  - every Horizon mark thinks (`RouteBusy` in `__root.tsx`, through `MarkStateProvider`);
  - the header's bottom border carries a short accent sweep (`NavProgress` in `AppShell`).

  A fast navigation shows neither.
- **A page's data**:
  - `Loaded` holds the content's place with a skeleton shaped like it. The skeleton fades in only
    after 150 ms (`.skeleton-in`), so a fast load shows nothing.
  - The content then arrives with `.arrive` (a 200 ms fade and a 4 px rise, ease-out).
  - Content that was already there when the page opened, such as the workspace store on a later
    visit, shows at once with no animation.
- **Skeletons** are built from `Skeleton` blocks in the page's own layout, so nothing moves when
  the content arrives. The shared shapes are:
  - `SkeletonList`: a list panel's rows;
  - `SkeletonCards`: a grid of cards;
  - `SkeletonLines`: rows inside a drawn panel;
  - `SkeletonHeading`;
  - `SkeletonCrumb`: a project's icon and name in the header.
- **The marks think** while anything loads: `useMarkBusy(active)` (`mark-state.tsx`) holds the
  thinking state, but only after 200 ms. A deploy or an answer that is playing wins over loading.
- **Shared placeholders now draw skeletons**, which covers most product pages without touching
  them:
  - `Connecting` in `components/ui.tsx`;
  - `Loading` in `tasks/ui.tsx` and `storage/iam/common.tsx`.
- **Shapes.** `Connecting` takes the page's shape (`SkeletonPage`), built from the same classes as
  the content:
  - `rows` (the default): a list panel;
  - `list`: a product's figures and list (Redis, NoSQL, search, streams, queues, tasks, Postgres);
  - `detail`: one database's name, tabs, figures and two panels;
  - `lines`: rows inside a panel or a form that's already drawn.

  Measured loading → loaded on the Redis and NoSQL lists and their database pages: 0 px of shift
  for the figures and the first panel. Before, the content moved 28 px (lists) and 12–24 px
  (database pages).
- **No page writes its own "Connecting to …" line any more.** Streams, queues, tasks and Postgres
  use `Connecting`. Queues' own "mark thinks" hook is `useMarkBusy`. The account page shows rows
  while the session loads, and says so (with Try again) when the account doesn't load.
- **Late sections** that are "nothing when none" go below everything that is already there, and
  arrive with `.arrive`.
- **Reduced motion**: skeletons don't breathe, nothing fades or sweeps, and the marks draw their
  static frame for the state.

For a new page:
1. Wrap what waits for data in `<Loaded ready={…} skeleton={…}>`.
2. Build the skeleton from the same layout classes as the content.
3. Never write a "Loading…" line or a spinner for a page's first load.

Buttons that are working (`Saving…`, `Deploying…`) keep their text: that is an action's state, not
loading.

The tabs' own "Loading …" lines went the same way in one pass (`loading-codemod.py`, kept with the
review pack): an element whose whole content was a loading line became
`<Connecting shape="lines" rows={2} label="Loading rules…" />` inside a `div` with the old classes.
That was 65 lines in 50 files, and the label keeps the words for screen readers. "Load more" and
"Older entries" buttons, `<option>`s and lines that mix in an error keep their text.

### The files a page is in (`apps/dashboard/chunks.ts`)

Left alone, the bundler writes a file for every set of pages with the same modules in common: 1,180 of them, and
305 for one opened card. `chunks.ts` says which modules share one. Two sets of modules share a file while what a page then loads for
nothing weighs less than the requests that saves; what people open most counts most, and the pages with a
budget (`weight-budget.json`) more than all others.

- What loads nothing later is never in one file with what does. A file has the names of all it loads later in
  it, so a changed page renames every file on the way to it, and everybody loads those again. The others keep
  their names from release to release.
- Files never import each other in a circle (`weight` fails on one). A stylesheet shares a file only with those
  the very same pages have, and a page gets what it shares first and its own last (`styleOrder`): of two equal
  rules its own holds.
- Nothing is listed by hand. A new page or package finds its place, and `pnpm --filter dashboard weight` says
  whether the first loads still hold.

### Data before the click (`lib/prefetch.ts`)

A route's `loader` starts the GETs its page makes first: `prefetch(paths)` from `lib/roll-api.ts`,
or `codeApi.prefetch(paths)` for roll code. TanStack runs it when the pointer rests on a link to
the route (`defaultPreload: "intent"`) and again when the navigation starts. The page's own first
GET of the same path takes that answer instead of asking again.

- Each answer is taken at most once, only within 10 s of being started.
- Any write (a non-GET call) drops every answer held, so a page never shows data from before its
  own change.
- An early answer never asks for sign-in. If it failed, the page's own call goes to the network as
  usual.

Every client goes through one wrapper, `viaEarly`: `roll-api.ts`'s `call` (Redis, NoSQL, search,
Postgres, streams), roll code's, queues' (`prefetchQueues`), tasks' (`prefetchTasks`), storage's
(`prefetchStorage`) and secrets' (`prefetchSecrets`). The
routes that use it are Redis, NoSQL and search (list and database), Postgres (`/databases`), Code,
streams, the queues overview, tasks, storage, a project's secrets, MCP and access, Approvals, and a
project's members, logs, metrics and previews, and roll code's repo pages (a repo, a change)
and owner pages. Pages that read once (members, logs, metrics, a
project's secrets) start with `prefetchOnce`: a hover's answer, never a remembered one. Storage's and secrets'
held answers are keyed by who's asking as well as the path (a console session, an account, a
token), so a sign-in or a switch between a hover and a click never hands one person's answer to
another. A storage prefetch never ends an expired console session or asks for sign-in.

Measured on a production build with every API call delayed 400 ms (Redis database page, two runs
each):
- Resting on the link for 300 ms before clicking: about 505 ms from click to content on main,
  about 175 ms with this.
- A direct click: about 500 ms either way. The loader starts at the same moment the page would.

**Going back to a page** (Linear's instant revisits): when a route's path was answered within the
last 60 s, the page's first GET takes that last answer at once, and the request started on the
way in is held for its next round. A page that polls shows the fresh data a moment later.
- Only paths a route prefetches with `instant` on are remembered. That's a fixed set of list
  reads, never a reveal.
- The secrets page doesn't poll, so it starts with `instant` off.
- A write forgets every remembered answer.

Measured: a Redis database page opened a second time with a direct click, every API call
delayed 400 ms. Content appears in about 478 ms on main, and 66–101 ms with no skeleton with this.

For a new page whose first GETs are known, add
`loader: () => prefetch("/v1/…", "/v1/…")` to its route, with the paths exactly as its client
asks for them.

### A page opened by its address (`lib/html-asks.ts`, `card-code.ts`)

Its HTML came first, then its code, and only that asked the API, so what a page shows waited for both. The three
go side by side now:

- **The data.** A route's `loader` also runs on the server, where `prefetch` and `prefetchOnce` write the paths
  down instead of asking. A script in the page's head asks for them, with the person's session, while the code is
  still on its way. Whoever asks for the same in the page's first moments gets that answer (`fetchRoll`). One that's
  refused is asked for again, one nobody took is dropped after 10 s, and a change drops them all. Signed out, or
  with a token in this browser, the HTML asks for nothing.
- **What changes in the meantime.** An answer asked for early is as old as the code took to come. A page that hears
  of changes on a live feed calls `forgetAsks()` before it reads again, and reads once more when the feed opens if
  it began with earlier answers (`beganEarlier`), since a feed tells only what comes after it opened.
- **A card's data.** `lib/first-asks.ts` has the paths each kind reads first, apart from its page's code: the
  HTML of an address with `?card=` asks for them, and so does a press on a card whose code isn't here yet.
  They're what the kind's `before` asks (first-asks.test.tsx), so nothing there wakes a resource, opens what's stored in it or
  lands in an audit log.
- **A card's code.** The HTML names the files of the card's page beside its own (`card-code.ts` has them from the
  browser's build), so they don't wait until all the code before them has run.

### Failing

- When rolld can't be reached, `roll-api.ts` says so in words: "Can't reach rolld at ….
  Is it running?" That's `Unreachable`, a `TypeError` as fetch's own is, so existing checks still
  hold. Pages no longer show the browser's "Failed to fetch".
- A page's first read that fails shows `LoadFailed` (`components/loading.tsx`) in the place the
  skeleton held: what didn't load, why, and Try again. Why is always a sentence
  (`inWords`), never a code such as `not_found`. Home, a missing project and the account page
  use it. The product pages keep their "rolld isn't running" panel, which says how to start it.
- Nothing pretends to have loaded:
  - Home shows "—" for the month's figures, not `$0.00`, when the projects didn't load;
  - MCP and access and Approvals no longer draw "No tokens…" or "Nothing waits for you" under a
    failed read.
- The sidebar keeps it short ("Projects didn't load. Try again"; the full reason is in its
  tooltip and on the page).
- When rolld goes away while a page is open, the page keeps what it last loaded, and the shell says
  so once under the header: "Can't reach roll. Trying again.", with the address where it isn't roll.sh's.
  That's Linear's offline line. `lib/reach.ts` is fed by every API client's requests (`reaching`):
  `roll-api`, roll code, queues, tasks, storage and secrets. A failed connection marks rolld
  unreachable and any answer clears it. The line waits 2 s, so a blip never flashes.
  - Before, the product pages swapped everything for their "rolld isn't running" panel, and the
    others kept old data with no word.
  - The panel now shows only when nothing has loaded yet (`offline && <nothing>`, as the queues
    pages already did).

- A page that breaks is roll's own page, not TanStack's "Something went wrong!" with a raw red box
  (seen on roll.sh/dashboard/code during a deploy, 2026-11-29; `components/error-page.tsx`):
  - The sidebar and the header stay; only the content area says "This page didn't load", with
    Try again (`router.invalidate()`) and Reload. Every Horizon mark shows `error` while it's up
    (`MarkStateProvider`). What the error said, the page and the first lines of its stack are
    folded under Details, with Copy for a bug report.
  - Two places catch: `ContentBoundary` around the content inside `AppShell` (a page's own render),
    and `RouteError`, the router's `defaultErrorComponent` (a loader that threw, or a route's code
    that didn't arrive). The route one draws the frame itself (`InFrame`), loaded lazily so it
    costs public pages nothing; if even that code won't load, the page stands alone.
  - The agents surface loads on demand, from the header, outside `ContentBoundary`. If its code
    doesn't arrive, the popup says so in its own place ("The agents didn't load…", Reload) and the
    page under it stays. Before, the failure reached the route's error page. The sealing crypto
    (`agents-seal.ts`) loads on demand too, but it fails as a rejected promise that its callers
    already show as an error, so it needs nothing more.
  - The crumb names the page that broke ("Code", "Project"), from the route's own head, which is in
    the route tree rather than the code that didn't arrive.
  - Off `/dashboard` (a repo, a share, sign-in), the error page sits under the public header and
    above its footer, as those pages' 404 does.
  - Errors reach someone (chosen 2026-11-29; the watchdog: a reversible choice, so pick and
    write it down). The error page and the agents popup's failure note send one report per
    error to the dashboard's own server (`POST /dashboard/client-errors`, `lib/client-errors.ts`),
    which writes one JSON line (`"event":"dashboard_client_error"`: kind, page, error name,
    message, the first stack lines, whether it was a replaced build) on stderr. On the fleet that
    is the `NodeLogs` group, stream `dashboard/…`, beside the server's own logs. Chosen over a rolld
    route: no new permission row, no store, no other thread, and the dashboard is what broke.
    The endpoint is open, so it takes requests from its own host only (the scheme says nothing:
    behind the load balancer the server sees http), 4 KiB at most, a fixed set of
    fields each cut to size, query strings dropped wherever they appear (a token in a URL never
    reaches a log), and 10 reports a minute per address with 300 for everyone. Nothing about who
    was signed in is sent.
    The fleet counts them (deploy thread, #1424): metric filters `RollCloud/DashboardErrors` and
    `DashboardStaleErrors` on `NodeLogs`, with alarms over 20 in each of two 5-minute periods and
    over 5 stale ones in one, outside the deploy rollback alarms. They need the line to stay one
    JSON object, `event` exactly `dashboard_client_error`, `stale` a boolean.
    A drawing never takes its page along: every canvas draws through `useDrawing` or `drawing`
    (`packages/brand/src/drawing.ts`), so a throw stops that drawing and the page stays. It's
    reported once as `"event":"dashboard_drawing_stopped"`, which those filters don't count.
  - A dashboard path that leads nowhere says "Nothing rolls here" in the frame too, with Home.
    Public pages keep their 404.
  - The deploy case: TanStack Router already reloads once when a route's code is missing, but its
    guard is per error message for the whole tab session, and Safari's message ("Importing a
    module script failed.") names no file, so after one deploy Safari never reloads again. The
    deploy thread's `lib/stale-build.ts` (#1385) reloads once a minute at most. This page is what
    shows when that reload didn't help: it says roll was probably updated since the tab opened, or
    the connection dropped, and offers only Reload (the browser remembers a module that failed, so
    Try again in the same tab can't work).

### Keeping it that way

Decided 2026-11-29: a ratchet, not a rule for everyone at once. `src/lib/loading-lines.test.ts`
fails on a page's own loading line in `src/components` and names the fix:
`python3 apps/dashboard/scripts/loading-codemod.py apps/dashboard/src/components --write`
rewrites it.
- The test matches what that script rewrites: a `<p>` or `<div>` whose whole content is a
  "Loading …" line. Buttons, `<option>`s and lines mixing in an error don't count.
- It was green on main when it landed. Lines in other threads' open PRs that predate it are in
  its `ALLOWED` set, so it never turns someone's CI red for work that predates it. At landing that
  was #1211's `search/performance.tsx: Loading metrics…`.
- Why a test and not a lint rule: there's no ESLint in the dashboard, and the dashboard's vitest
  run is part of every gate already.
- Widened 2026-11-29 to "Reading …" and "Looking …" lines, which pages used as much as "Loading …"
  (Metrics' "Reading its services…", a run's "Loading the run…", a panel's "Reading rows…"). 28
  panels and dialogs whose whole content was such a line hold the content's place with
  `Connecting shape="lines"` now, the words kept as what a screen reader hears: 13 by hand
  (lines inside a ternary or an early return), 15 by the codemod, which learned the same words.
  #1211's slow log line joined `ALLOWED`. Inline status words (a select's option, "Load more"
  turning into "Loading…", "Reading history…" beside a blame) stay words. The last panels holding one shimmering
  word got the skeleton too (2026-11-29): Queues' six `Empty` panels through `EmptyLoading`
  (`queues/ui.tsx`), a repo's roll.toml and the agents' share list. Left as words, on purpose: a
  form field's "Loading owners…", a dropdown's "Loading repos…", the conversation's own placeholder.


The same for what later passes settled (2026-12-02): `src/lib/conventions.test.ts` fails when a
component outside the agents surface and the marketing pages brings one back, and names the fix:
the browser's `confirm()`/`alert()`/`prompt()` (use `confirmAction`), `bg-white/[…]` (white on
white in light mode; use `bg-fg/[…]`), a 12 px lucide icon (`size-3`; icons are 14–16 px), or a
row a click opens that a keyboard can't reach (spread `pressable`). Five elements stay click-only
on purpose and are listed in the test. Re-running this thread's scans over main on 2026-12-02,
after a day of other threads' dashboard work (232 files), found none of them back.
### Who's asking

Everything `lib/prefetch.ts` holds or remembers is dropped whenever the caller changes: sign-in,
sign-out, another token, another account, or the storage console's session (`notifyTokenChanged`,
`setToken`, `setSession`, `clearSession`). Signed-in people use a session cookie, so the keys alone
can't tell two people apart. Before this, signing in as someone else within a minute could show the
last person's list for a moment.

### Weight

Every dashboard page used to download the agents canvas, about 336 KiB compressed of its 800 KiB of
scripts, before its own content showed: the header's `AgentsControl` imported it statically. Now
it loads the canvas lazily:
- 3 s after the page loads, once the browser is idle (idle alone came while the page still waited
  for its data);
- or when the pointer rests on the agents pill;
- or when the agents open.

Measured on Home with a production build (alternating runs):

| | main | now |
| --- | --- | --- |
| scripts before the projects show | 800 KiB | 402 KiB |
| to content on a 1.6 Mbit/s, 150 ms link | 6.2 s | 4.2 s |
| to content on a 9 Mbit/s link | about 1.4 s | about 1.4 s (the API's round trips dominate) |

Opening the agents after that warm-up is unchanged. Opening them within the first 3 s waits for the
canvas's code, a trade made on purpose.

The sealing crypto (`@noble/*` in `lib/agents-seal.ts`, for keys set on a machine, a gateway or a
secret request) now loads on the first seal: 402 → 386 KiB before content. What's left of the
agents in the shell (`layer`, `agents-store`, `identity`, about 61 KiB) is what the header's counts
and the sidebar's running agents render.

Measured again 2026-11-29 after the error page, ⌘K's places and the error reports: 392 KiB of scripts
before content (+6 KiB). Kept as is. The biggest part, the palette (about 4 KiB compressed), could
load on the first ⌘K, but that's about 1% of first load against a wait on the first press.

Re-measured on a quiet machine (load average 6 on 36 cores, 2026-11-29 22:40, five runs): 4.1 s
to content on the 1.6 Mbit/s, 150 ms link (4111–4143 ms), with the same 392 KiB of scripts. The
7.0 s read earlier at load 60 was the machine, not the page.

Looked at again 2026-12-02, with a sourcemap of every chunk (`vite build --sourcemap`, then
minified bytes per source). Two leaks, both fixed:
- **The entry.** TanStack splits only a route's `component`; its `loader`, `head` and
  `pendingComponent` go in the entry every page downloads first, with everything they import. That
  was all of the products pages' copy (`lib/marketing.ts`, 22.5 KiB minified), the secrets, tasks,
  storage and queues clients (their loaders' prefetches), the share page's replay stats and the
  repo pages' sections (their skeleton). They load on demand now (`prefetchVia` in
  `lib/prefetch.ts`, `await import()`, `components/repo/table-skeleton.tsx`): 356 → 287 KiB
  minified, 119 → 92 KB gzipped (#1627). apps/dashboard/AGENTS.md says so for the next loader.
- **Pages with many tabs.** A project's secrets, a search cluster and an apps service shipped every
  tab in one chunk. Their other tabs now load on demand (`components/on-demand.ts`: `onDemand`,
  `useWarm`), warmed a few seconds after the page has its data and the browser is idle, as the
  agents canvas is (#1630).

Scripts a first visit downloads (compressed; a production build, warm-ups off, everything fetched
in 8 s; two runs gave the same numbers):

| page | main | now |
| --- | --- | --- |
| Home | 435 KiB | 424 KiB |
| a project's secrets | 592 KiB | 531 KiB |
| a search cluster | 563 KiB | 462 KiB |
| an apps service | 527 KiB | 467 KiB |

Home, looked at next: `lib/search-api.ts` re-exported `parseConsole` from `lib/search-console.ts`,
so every page that lists a project's resources (Home, a project, a product's list) downloaded
search's console code. Its one user imports it directly now: Home 425 → 418 KiB, a project 488 →
480, Postgres 383 → 376. What's left on Home is React and the router (about 160 KiB), the shell,
the agents' header pieces counted above, and the products' clients that Home's resource list joins.

Tried 2026-12-26 and dropped: **splitting Home further**. The settings' API clients, the demo and small
things in big modules moved out of Home's way (`home` 901 → 839 KiB), and `chunks.ts` grouped files for
Home with all it opens. A visit then fetched 362 KiB compressed for 438. But what Home doesn't share
with a project any more, opening a project has to fetch. In Chromium, medians of seven rounds over
HTTP/2, a project pressed as soon as it shows, also with the project page's code asked for the moment
Home has drawn its projects:

| | main | split | split, project's code early |
| --- | --- | --- | --- |
| 10 Mbit/s, 60 ms: Home's first project | 904 ms | 856 ms | 866 ms |
| then the project opens | 278 ms | 358 ms | 294 ms |
| 1.6 Mbit/s, 150 ms, a processor 4 times slower: Home's first project | 3911 ms | 3579 ms | 3610 ms |
| then the project opens | 1183 ms | 1539 ms | 1517 ms |

The first page got sooner by what the next one lost, and a project is opened far more often than Home
is loaded anew. Once Home had been open a while, the early version was the quickest on the slow line:
579 ms for main's 837 after one second, 624 ms for 1787 after four, while the agents' code was coming.

What stayed is the early part without the split: Home as it was, and the project page's code asked for
once Home's projects and their spend are there (`lib/early.ts`, `ProjectsPanel`). Medians in Chromium over
HTTP/2 on the slow line, from the press to the open project:

| pressed after Home's first project | before | early |
| --- | --- | --- |
| at once | 1231 ms | 1214 ms |
| 1 s | 711 ms | 471 ms |
| 2 s | 3408 ms | 614 ms |
| 4 s | 1634 ms | 462 ms |

On 10 Mbit/s a press takes about as long as before. Home's own times stayed within chance (56 pairs of loads), and a visit
fetches 47 KiB more as sent (1216 before). Started a moment sooner, while the spend was still being read,
it made that 34 ms later. For somebody who saves data (`savesData`) none of a later page's code is fetched early.

Two things to know before trying again:
- `home` alone misleads. The first version took 62 KiB off it by moving code into what Home loads a
  moment later, and a visit fetched 8 KiB more. `home-opened` in `weight-budget.json` counts both.
- The budgets are KiB of minified files. What a visit fetches is about a third of that.

## On a phone

- **A project's canvas is one column of cards** below 640 px, in reading order (by row, then
  column), full width. Cards are tapped to open, never dragged, so the finger scrolls the list. At
  their desktop positions they sat half off a 390 px screen, and dragging fought scrolling. The link
  lines and the previews overlay are canvas-only.
- **The secrets page's views are one select** below `md`: Overview, each environment (with its
  count), then the project's views (Health with what's to fix). The bar ran off the right edge
  with no sign of the rest.
- **The figures (`Stats`) wrap instead of clipping** below `sm`: two share a row at 390 px, and a
  word value ("scaled to zero") or its sub-line ("wakes on the first connection") was cut off with
  no tooltip. The value is 18 px there (20 px from `sm`) and both lines wrap.
- **A service's deployments read on a phone** (#2206): each row's figures broke inside phrases
  ("ready / in / 2.3 s") in the column beside its buttons. They're one line that wraps between
  figures, and below 640 px the buttons go under the row. Its addresses and a deployment's message
  are 24 px targets. Driven on a real nginx service: Roll back's two-step works at 390 px, and so
  does a preview note's reply.

## Keys (`components/go-keys.tsx`)

Linear's "G then H", in every page's frame:
- `G` then `H`, `C` or `A` goes to Home, the list of repositories, or MCP and access.
- In a project, `G` then `P`, `S`, `V`, `L` or `M` goes to its canvas, secrets, previews, logs or
  metrics.
- `?` lists them, with ⌘K and ⌘J.

Never while typing in a field or a terminal, and never over the agents, which have their own keys.
The letter after `G` is caught before the page's own handlers (in the capture phase), so it never
also acts on the page: a change's `A` approves and secrets' `H` opens its history.

⌘K goes places too (`lib/jump.ts`), as Linear's and Vercel's do: before, its "Search or ask" only
asked. Typing lists the pages of the products this rolld runs, every project and its secrets, and
every resource (with its project), each matched by the start of any word ("shop sec", "cache"), from
the workspace store the sidebar already holds, so nothing is fetched. ↑ ↓ pick, Enter opens, and the
last row still asks roll. The input is a combobox over a listbox, so a screen reader follows the pick.
Since 2026-12-05 it also lists a project's other pages ("shop logs", "shop settings", which opens
its settings over the canvas, `?place=settings`), the access pages ("new token", "audit") and the
shell's actions (New project, Agent settings, Sign out), as Linear's lists its commands. A tie
shows actions first (a verb wants the action), and a project's other pages after the resources (a
project's name shows its cards). Escape closes it whether or not places are listed.
A project's environments are listed too ("shop production" opens its secrets there), by the names
this browser last saw on the project's canvas or secrets page (`lib/known-envs.ts`, localStorage):
the workspace store doesn't hold them, and ⌘K fetches nothing to search.
Opened with nothing typed it lists Recent first, as Linear's and Vercel's do: the last pages this
browser opened that are still places (`lib/recent-places.ts`, localStorage; the page open now left
out), the first picked so Enter opens it, roll's suggestions under them.

**Enter submits** (2026-11-30). In New token and New service, Enter in a field did nothing: their
inputs had no form. New token's fields are a form now (its rules builder stays outside, so its
buttons don't submit). Where a form would catch other buttons (pickers, tabs), `enterSubmits(ready,
submit)` in components/ui.tsx goes on the container instead: Enter in a text field does what the
primary button does, under the button's own condition, unless the field took Enter itself. It's on
New service, the secrets link dialog, search's query rules (new ruleset, a rule, the test) and
migrate's source step, and a grant's name on MCP and access (not its rules builder).
On MCP and access's policy, Enter in a number that saves when it's left (a token's longest
lifetime, its idle days, the wait for a person) leaves it, so it saves; in the agent asks and
approval rules' add rows it adds. Enter also creates a search watch, a machine client, an
enterprise provider and an AI client (from its name; never from a rules builder's fields), and adds
a preview deploy hook. `apps/dashboard/scripts/enter-does-nothing.mjs` lists inputs with no form or
key-handling container around them in their own file: 80 in 47 files, from 146. Enter also opens
an app's shell, downloads a path from it, and saves a protected environment's approval policy.
Left on purpose: the audit filters (both apply as you type), MCP's consent screen (giving a client
access stays a click), search pipelines' processor fields (one document, saved from its editor)
and a protected environment's type-the-name delete.

## The project page

- **Adding is one box** (`workspace/add/`): a link, a name, a pasted compose file or `.env`, or a
  dropped folder says itself what it is, and Enter adds it. The header's Add and the `A` key open it in
  the middle, a double-click or a right-click on open canvas opens it there and what's added lands on
  that spot, and an empty project has it on its canvas. Typing starts before its code is here
  (`add/coming.tsx` keeps the letters). A pasted `.env` shows names only.
- **A card's "Connect to…"**, or its "+", opens the same box for that card: what's here and not joined
  yet, and each kind that can be made for it, linked as soon as it exists (`Staged.link`).
- **What somebody may not do isn't offered** (`workspace/may.ts`, `GET …/can`). Secrets is the
  exception: it stays in the box with "Ask", because people looked for where it had gone.
- **New service is two steps, not one form** (2026-12-03; `apps/new-service.tsx`,
  `new-service-source.tsx`). It was four tabs over one long column that asked for everything at
  once (type, port, health path, root, variables, the build plan) in a 340px sheet, with a red
  "roll code didn't answer" on top when there were no repositories to list. Now, as Railway's
  and Vercel's imports do:
  1. **Where is the code?** One searched list: roll code's repositories (the project's first),
     GitHub's that roll's App can see (imported on the way in), then the other ways (an image, a
     folder from this computer, a starter, a template or a file). A Git URL or an image pasted
     into the search is offered as what it is. Nothing is picked for the person, and roll code
     not answering is one quiet line, since a URL, an image and a folder still deploy.
  2. **Check it over, then deploy.** What rolld read from the tree in one line (framework,
     start command, port), the whole plan and the Dockerfile a click away; the name and branch;
     a monorepo's folders; the databases the code uses, ticked. Everything roll has a default
     for is folded under a line that says the default ("Settings: Web · port 3000 · checks
     /api/health", "Variables: none yet"). Back keeps what was filled in for the same source; a
     different source starts clean (a login typed for one host never follows to another).
  It opens in the canvas's popup (`workspace/make-popup.tsx`), and **the deploy stays on the
  canvas**: the new card is there and follows its first build, and once the app runs the canvas says
  so and offers to open it.
- **No Secrets row under a project in the sidebar** (2026-12-03). Secrets are the card on the
  canvas, opened and edited there; the sidebar lists projects and nothing inside them.
- **The canvas is the project; its other pages are behind it.** There are no tabs. Previews is a link in
  the header, and "All logs", "All metrics", People and Settings are under "…"
  (`workspace/project-menu.tsx`). Previews, logs and metrics have "Canvas" to go back; People and
  Settings open over the canvas.
- **The canvas** (`workspace/canvas/`) pans (drag open canvas, or scroll) and zooms (pinch, ⌘/ctrl and
  scroll, a mouse's wheel, or the buttons in its corner; one of them shows every card). A card is
  dragged where somebody wants it, Shift and a drag picks several, and only Tidy arranges them
  (`canvas/tidy.ts`): apps on the left and what they use to their right, in as many columns as show all
  of it largest, with the fewest lines crossing. What's in order stays. ⌘Z takes back a move, and a card
  taken off. On a phone the cards are a list, what's wrong first.
  A card has its kind's mark and tint, its name, the one number that matters, what it uses or what uses
  it, its state and this month's cost. Its state is what its page's top row says: each kind has one
  function for both (`lib/look.ts`; a kind's own is in its `look.ts`). Where a product's list can't say
  it, a few cards of each kind ask (`workspace/looks.ts`), and until then a card isn't green. Red is
  only what's broken. A card opens wherever it's pressed; only a real button on it does its own thing.
- **The canvas's ground** (`workspace/board-field.ts`) is the agents canvas's dot field, drawn on
  one canvas under the cards and in their world: the dots swell, glow and lean away around the
  pointer (the answer trails it a beat), a click on open canvas and a card arriving send a ripple,
  and the field sweeps while something is being made. The lines between joined cards are drawn over it
  (`canvas/lines.ts`). Nothing is drawn again while nothing moves (the resting
  field is one pattern fill); it pauses offscreen and holds a still frame under reduced motion.
  A button's zoom and a fit move the cards and the field on one clock, in script: a CSS
  transition on the cards left the dots behind.
- **Secrets on the canvas.** The project's secrets are a card (`workspace/secrets-say.ts`): its
  environments, each with its count, and how much there is to fix. It shows once the project holds a
  secret or has anything else on its canvas, to whoever may read them. It opens their page over the
  canvas (`components/resource/secrets/`), and its "…" opens one environment. Its spot is kept with the
  project (`secrets_at`), so it's the same for everybody.
- **A card opens as a page over the canvas** (`components/resource/`): its places in the sidebar, and
  closing it goes back to its card. `ready` in `page.ts` lists the kinds that do.
- **A resource's sheet** (`ResourceSheet`, 2026-12-03; for Postgres, the one kind that
  doesn't open as a page) was a column of boxes: three figures each
  in its own, a table repeating them, two more boxes and a paragraph for the month, a footer for
  one rare button, and half the canvas's height left empty under it. Now its address, then one
  strip of figures, the month in one line (so far, the projection, a meter of how far the month
  is), the facts the figures don't already say as a plain list, and what it's joined to on the
  canvas ("Uses" for a service, "Used by" for a database: a click opens that card). Remove from
  project is under More in its head. It ends where its content does
  instead of running to the canvas's foot.
- **The header** (`workspace/project-header.tsx`) has the project's name, which opens its settings, what
  wants somebody's eye ("2 to fix" goes to the next of them), who's here, Previews, "…", the changes
  waiting to deploy, and Add. What there's nothing of takes no room. On a phone the people, the previews
  and what others changed are behind "…", and the changes get a line of their own.
- **No footer strip.** Its counts and spend repeated the sidebar.
- **The sidebar's usage card** is two lines: the month, its spend and the projection, then the
  month's meter.


## The New agent popup (#1322)

- One surface, the composer's own: `Composer` takes `bare` and draws no frame of its own.
- The title, the text and the controls start on one left edge (16 px).
- Every footer control shares one style (`CONTROL` in `composer.tsx`, T3's `ComposerControl`).
- Worktree is a pressed chip (still `role="switch"`).
- The key hints are a footer bar flush with the bottom edge, on one line.

## The Horizon mark before hydration (#1326)

`HorizonMark` shows the static mark (its text colour masked by `horizonSvg()`) until its canvas
draws the first frame, so the logo is there in the server's HTML.

## Accessibility (axe-core, WCAG 2.1 A and AA, every page, dark and light)

Fixed (2026-11-29):

- A Horizon mark or globe passed `label=""` (beside words that already say roll) was an image with
  no name on every page; an empty label now hides it (`aria-hidden`), a label still names it.
- The project page's closed agents drawer was hidden from screen readers but still took focus;
  it's `inert` while closed.
- An accent link inside a sentence differed from the text by colour alone (1.8:1). Links in a
  `<p>`, or a div marked `data-prose`, get a faint accent underline, full on hover.
- Streams' partitions select had no name; the queues overview's figures were links inside a `<dl>`
  (not allowed there); two status dots in the agents canvas had a label on a plain span.

- Dialogs (axe and a Tab walk with each one open): the ⌘K palette and the keys list (`?`) weren't
  dialogs to a screen reader and Tab walked out of them onto the page behind. Both are the shared
  `DialogSheet` now (agents/ui/dialog.tsx): named, focus kept inside and given back, Escape and a
  press outside close them. The agents popup isn't modal on purpose (the sidebar stays in reach),
  so it dropped `aria-modal`; opening it from a link left focus on the page, and now it takes the
  keyboard (unless a field inside already did) and gives it back on close.

- Focus you can't see (a Tab walk over the main pages, checking each focused control shows a ring
  or a border): every control does, but three closed panels faded to nothing while their controls
  stayed in the Tab order. The project's Add menu, the header's "waiting for approval" popover and
  an app's Save bar are `inert` while closed now, as the account menu and secrets' history already
  were. The canvas's cards show focus with their accent border, inputs in a box with the box's.

- Reduced motion (every page with "reduce" on and the API slowed, sampling
  `document.getAnimations()`): everything holds still except a busy card's border on the agents
  canvas, which kept breathing (1.6 s, forever). It now holds at its peak, so the card still reads
  as busy. What's left are 150 ms colour and opacity fades on hover, which don't move anything.
  Canvas engines and motion's springs aren't CSS animations; they read `useReducedMotion`.

- Text contrast, chosen 2026-11-29 (the watchdog: a reversible choice, so pick and write it
  down). Nearly every axe failure left was `--subtle`, 2.6 to 3.5:1 against AA's 4.5:1, on the
  agents ladder (Linear's values) and on the public pages' root tokens alike. The choice: pass AA
  everywhere, and lift `--muted` with it so the two levels stay a step apart, rather than keep
  Linear's values (they fail) or raise subtle only for small text (two greys for one meaning).

  | tokens | `--muted` | `--subtle` |
  | --- | --- | --- |
  | agents, dark | `#8a8f98` → `#989da6` (5.3 → 6.3:1) | `#62666d` → `#81858c` (3.0 → 4.65:1) |
  | agents, light | `#63666d` → `#55585f` (5.1 → 6.3:1) | `#8f9299` → `#696c73` (2.8 → 4.66:1) |
  | root, dark | `#8f8f8f` → `#959595` (5.8 → 6.3:1) | `#5c5c5c` → `#7e7e7e` (2.8 → 4.65:1) |
  | root, light | `#6b6b6b` → `#5a5a5a` (4.9 → 6.3:1) | `#9a9a9a` → `#6e6e6e` (2.6 → 4.64:1) |

  In light mode the accent, ok and danger colours were too light to read as text on white
  (`#4c8dff` 3.2:1, `#3ddc84` 1.6:1, `#ff3b30` 3.1:1). Light mode takes the same hues a step
  darker: `#2065df` (4.66:1, and 5.27:1 under white text), `#167b43` (4.71:1), `#d61c11`
  (4.61:1), since `#bf160c` (#2153: an error box's red text on its own 10% tint, `bg-danger/10`,
  was 3.9:1; 4.71:1 now). Dark mode keeps `#4c8dff`, which passes there.

  Ratios are the worst case over the surfaces each sits on. To go back, restore the left-hand
  values in globals.css (four lines a mode) and docs/code/agents-design.md's "Text levels"; the
  review page has before and after.

Left, in the agents canvas's own design: a view's options button inside the views tab list, and
draggable cards (`role="button"`) holding buttons of their own. Both work by keyboard; fixing them
means a different structure, not a label.

## A service's alerts (#2208)

Driven on the e2e rolld with roll apps on. An nginx service's log alert fired from requests, then
was acknowledged, silenced and left to clear, on a desktop and at 390 px.

- **The service's page shows its open alerts.** While one fired, the page said "Running" in green
  and nothing else: the alert was only in the project settings sheet's Apps tab. Each open alert in
  the shown environment is a line in the strip that holds its conditions: what fired, since when,
  Acknowledge, and a button to the tab that shows why (Logs or Metrics). An open silence is a line
  there too.
- On a phone, a strip line's buttons go under its text. Alert rows wrap instead of cutting what
  fired ("its log s…" on the alert link's page), "Ack" says Acknowledge, and a silence's End now is
  a 24 px target.
- Recipe: PATCH `run.alerts.log_match`, then deploy again (alerts read the live deployment's
  settings), then curl the service with its `Host`. It opens within a minute and resolves about
  five minutes after the requests stop, asleep or not.

## A project's notifications (#2214)

Driven with roll apps on, delivering only on the machine: a webhook to a local receiver
(`ROLL_APPS_ALLOW_PRIVATE=1`) and email to the accounts outbox. A real log alert's email reached
the members with its Open and Acknowledge links.

- **A target's Test says what it got back** under the target ("Test sent: it answered 200.", or
  why it didn't arrive). A successful test showed nothing, and Deliveries still said "Nothing sent
  yet" (a test isn't a delivery).
- **A target reads "30 events · every service · every environment"**, with the list on hover,
  not five lines of event names. Once there's a target, the add form (about 50 checkboxes) is
  behind "Add a target".
- **The sheet's three "Add" buttons name what they add** (target, drain, domain). On a phone a
  target's buttons wrap (Remove ran off the sheet, clipped), and an open alert's time and
  Acknowledge go under what fired. `CopyButton` and Redeliver are 24 px targets.
- roll apps': an email target's Test by the operator's token says "the project's owners has no
  one who can sign in" for a target set to members (`notify.rs`); in #2214's description.

## Making an organisation, on a phone (#2218)

Driven at 390 px. Ada made an org and invited bea by email. Bea got a roll account from the
operator's invite. Then, signed out, she opened the org's invite link, signed in and accepted.

- **An invite link opened signed out waits while its person signs in.** The page takes the link's
  token out of the address bar, and its Sign in came back to `/dashboard/invites` without it. A
  project's invite, which only its link answers, was lost: "No invites waiting". The tokens wait
  in the tab's `sessionStorage` (never the address bar), are offered once on return, then are
  forgotten.
- **Without a roll account there's no way in** (roll is invite-only). The signed-out page says to
  ask for an invite to roll, and so does the inviter's link note.
- A pending invite's address is whole above Resend and Revoke on a phone. "2 members",
  "Customise pins", "Manage" and the People tab's names are 24 px targets.
- Left: a member sees "Customise pins" on the e2e rolld because it requires no auth
  (`auth.required: false`: everyone is roll code's admin). Member-only UI can't be checked there.

## A service's tabs on a phone (#2223)

Driven at 390 px with roll apps on: Logs, Metrics, Events, Variables, Domains, Usage, Jobs and
Settings, on an nginx service with traffic and 404s.

- **A log line's time, source and level are a row above its text** on a phone: beside it, the
  text had a third of the width, and an nginx error took twenty lines. "context" shows on touch,
  and the Filter field has a name.
- **An event names 8 and "and N more"** (all on hover; a variables change named 92), and
  `deploy.vulnerable` is a sentence. On a phone, an event's time is above it.
- The quiet icon button (`p-1 text-subtle hover:text-fg`, 22 px, in 18 files) is at least 24 px
  (`min-h-6 min-w-6`: `SureButton` says "Sure? Remove" in the same element). Domains' links and
  variable values are 24 px too.
- `highlight.test.ts` flaked under load: shiki's 500 ms per-line `tokenizeTimeLimit` ran out
  while the grammar first compiled. The test warms the grammar first.

## Billing turned on (#2226)

Driven against `scripts/billing-fakes.mjs` (no call to Stripe): Free to Pro through the stand-in's
Checkout, $27.77 of machines against $20 included, then a failed payment, on a phone and a
desktop.

- **On a phone each plan is a card.** The compare table's sticky labels left a plan and a third:
  Team, Scale and Enterprise were off the edge, and Choose Pro was cut. `useNarrow` picks one
  layout, so only one is in the DOM.
- **Back from Checkout the page says where the plan stands.** It said nothing, and Stripe's
  webhook can land after the person: "Payment taken…" while it reads the account again (2 s, 15
  times), then "You're on Pro now."
- Fine as they were: overage and the projection to the cap, spend by machine, the failed
  payment's banner and the cap.
- Recipe: `pv-restart-billing.sh` (it needs `ROLL_MACHINES_IMAGE`), plus the stand-in with
  `ROLL_URL` set to the e2e rolld. Usage comes from `POST :12112/fake/usage`.

## The data products on a phone (#2229)

Every tab of the e2e project's Redis, NoSQL, search cluster, bucket, tasks, streams, queues and
databases at 390 px, the whole page (the check had looked at the first screen only).

- **A bucket's path slid under its filter:** the path's nav could shrink below its text. On a
  phone it's a row of its own.
- **Small targets below the fold came from a few shared class strings:** icon buttons
  (`rounded-md p-1 …`, 22 px), chips (`rounded-full … py-0.5 text-[11px]`, 23 px), quiet text
  buttons (`text-[12px] text-subtle hover:text-fg`, 18 px) and panel-header links. They were
  changed inside `<button>`, `<a>` and `<Link>` tags only (42 files). A codemod's tag regex must
  allow `=>` (`(?:=>|[^>])*`), or it stops at `onClick={() =>`.
- The tasks chart's series say which is shown (`aria-pressed`), and a bucket's filter has a name.
- Recipe: `/tmp/polish-tour/data-all.mjs <path#tab…>` checks whole pages (`data-cls.mjs` prints
  each flagged control's class, to find it in the source). Products pick their tab from the hash.

## Controls at 24 px, kept (#2233)

`conventions.test.ts` fails on a `button`, `a`, `Link` or `SureButton` sized only by a small
padding (`p-1`, `p-0.5`, `py-0.5`…) with nothing setting its height, and says what to add. With
main's `access/builder.tsx` put back it failed at its five chips. A TypeScript AST codemod fixed
the 75 it found (32 icons, 43 chips) by adding `min-h-6` (`min-w-6` for an icon; a link also needs
`inline-flex items-center`). Not ruled: text buttons with no padding (74), many inside sentences,
which WCAG exempts.

## A label holds one control (#2241)

Driving previews' "Flows in other browsers" (#2210) on the e2e rolld rebuilt from main: its
Firefox and WebKit checkboxes were both named "Flows in other browsers", because a settings `Field`
is a `<label>` around its children, and a label around labels names every control after the field.
The screenshots' "Other browsers" had the same bug. Both are `<Field group>`, a group is a named
`role=group`, and `conventions.test.ts` fails on a `<label>` (or a `Field` without `group`) holding
a `<label>`. Real Firefox and WebKit runs weren't seen: main's preview was asleep, and waking it
takes a push and three runs in Docker. #2210's tests cover the results.

## The access pages on a phone (#2245)

Caps per person (#2230) set from a phone through the policy's review sheet, then a token made in
the builder.

- **With a rate cap set, the builder couldn't make a token**: it sent no rate, and the API refused
  ("set rate_per_minute to 60 or less") under a field that still said "No limit". It reads the
  policy now: it sends the cap when none is typed, says it, refuses more before Create, and offers
  only the lifetimes the policy allows (`expiriesUnder`). Only the operator can read the policy,
  so a person's builder still meets the refusal (in #2245 for the access thread).
- Seven small links and buttons on the access pages are 24 px.

## roll code's pages on a phone (#2247)

Twelve pages of `acme/web` at 390 px, whole page: the repo, a folder, files, changes and a change,
commits, the queue, CI, work items, settings and search. A change's "Open on a phone" (a QR code)
hides on a phone, where its link is the way there, as in the preview sheet (#2202). Its preview
links, search's results and case toggle, the repo's latest changes, a folder's ".." and CI's docs
link are 24 px. The rest read top to bottom as they were.

## The account page on a phone (#2249)

Ada's account, billing and invites at 390 px, whole page. The account page had no title on a
phone (its "Account" was the header's crumb, which a phone doesn't show); it has an `<h1>` now.
Deleting the account comes last, after an admin's sections too. "Add a passkey" no longer clips
beside its note, and the email's Change is 24 px.

## Light mode on a phone, and a password on Home (#2252)

axe at 390 px in light and in dark, with WCAG 2.2 (`wcag22aa`), is clean on 26 pages
(`/tmp/polish-tour/a11y-phone.mjs`). Home's agents prompt and Open agents are 24 px. Home showed
a queue's `amqp://guest:guest@…` under "Not in a project": `maskUri` hid only `postgres://`
passwords. It hides any scheme's now (`lib/mask-uri.test.ts` fails on main's).

## Credentials, and a new install's first run (#2254)

- **No credential shown where nobody asked:** 29 pages' text and attributes on the e2e rolld have
  no URL with a password and no roll token outside a Reveal (`/tmp/polish-tour/creds.mjs`, proved
  on planted values; it scans each text node, since joined text loses a token's word boundary).
  The one leak was Home's `amqp://` (#2252).
- **A brand-new install on a phone** (`start-rolld-fresh.sh`: rolld.new on an empty home, API
  17311): empty Home, a first project, its first Redis, in a few taps. Home's agent ideas assumed a
  repository ("Review my open pull requests"); without one they offer a project, a repository or
  what roll can run. A project's canvas has no title, so on a phone its header shows the crumb
  (`AppShell crumbOnPhone`), which opens its settings.
- Left: "There's no owner on this roll yet" under Home's prompt names no step (the agents
  thread's `use-connection.ts`).

## The keyboard again (#2257)

The Tab sweep (focus visible) and focus return over 27 pages, dark and light, on the e2e rolld.
A member's, a group's and a deployment's role selects (`outline-none`, nothing else) and a page's
current tab (its focus colour was the one it already had) show focus now. Every popup gives focus
back on Escape. "New agent" opens the Agents popup with its sheet, so it takes two Escapes (the
agents thread's call). The harnesses skip a page that moves by itself, see `::after` rings and
close layered popups. #2257 also fixed a race in #2226's billing test (an effect clears
`?checkout=done` after the render the test found; a slow CI shard read in between).

## First loads again (#2261)

Compressed JS a first visit fetches (production build, warm-ups off, 8 s, two runs alike;
`~/.cache/roll-polish/weight.mjs`): Home 366 KiB (424 on 12-05), a project 410, its secrets 509
(531), a service 413 (467), a search cluster 428 (462), Redis 355. A change's page was the
heaviest at 567: its preview block imported five small parts from the whole preview sheet (and its
session replay), `lib/ci` took one line from the access client, and a bot reviewer's live head
always loaded. They're `workspace/preview-parts.tsx`, `lib/shell-word.ts` and an on-demand
`LiveBotAvatar`: 475 KiB. `scripts/weight.mjs` checks the change page too (`change`, 1,120 KiB).

## The public pages' first loads (#2263)

Same method as #2261. An org and a person's profile were 302 KiB, a repository 314, a file 260,
changes 245, commits 170. Every owner and repository page carried Base UI's select (about
26 KiB) for the Repositories tab's filters: a repository's page imported one chip (`Topic`) from
`owner/owner-repos.tsx`, and the owner and profile pages imported the filtered list up front.
`OwnerRepositories` is `owner/repositories-tab.tsx` now, loaded when the tab opens: an owner 249
KiB, a repository 260. `scripts/weight.mjs` checks a repository's page too (`repo`, 630 KiB).

## A project's page, 410 KiB: near its floor

Listed on 12-10 (`/tmp/polish-tour/weight-list.mjs`). The agents store, the bots team, bot
avatars and the agents client come with the app shell (the header's agents control and the
sidebar's Bots section, on every page), and `agents/identity` draws project icons, which the
sidebar shows everywhere too. The page's own chunks are the page (25 KiB) and the product clients
its canvas lists resources with (`apps-api`, `previews-api`, `secrets-api`, 5-7 KiB each).
Nothing to move.

## Tablet widths (#2267)

Eighteen pages, whole, at 768 and 1024 px. A project's Agents column starts open when it has a
repo, and closed only below 768: beside the sidebar at 768 it left the page about 230 px (a
previews row ran off, the members' table lost a column). It starts closed below 1024 now.
An owner's pinned names, latest landings and "Search and filter", a repo's latest-change link and
"Delete database" / "Delete stream" were small at desktop widths (fixed only for phones, or never);
they're 24 px at every width. The canvas at 768 is a board scaled to fit: its sizes are its zoom's.

## Links to things that are gone (#2271)

Fourteen links to things that don't exist. Redis, NoSQL, search, a bucket, a project and a
service name what's missing and link back; unknown routes and the public pages are a 404 with a
way home. A link to a stream that isn't there silently showed another stream: it says so now
(`missingStream`, tested). A missing token showed the API's "no token tok_…": the access pages'
`usePoll` notes a 404 (`missing`), and the page says what may have happened. Left: change #999
gets the general public 404, as GitHub's missing pull request does.

## A hundred flows (#2275)

Previews raised a project's flows from 20 to 100. The Flows list puts failing flows first (in any
browser), then flaky ones, counts the failing in its header, and past eight has a search by name,
page or service (`shownFlows`, tested).

## Lists that grow (#2277)

Previews, sessions and a bucket's objects had a search, and notes have their All open and
Unanswered tabs. A project's members had nothing, and a repo's issues only state tabs: past eight,
both have a search now (handle or address; title, number or label, on the list and the writers'
board). `lib/find.ts` (`found`, `FIND_FROM`) is shared with the flows'.

## ⌘K reaches everything (#2279)

Typed in ⌘K: billing, invite, flows, tokens, organisation, notifications, alerts, passkey,
sessions and spend limit found nothing (only the ask suggestions). `lib/jump.ts` has Billing,
Invites, New organisation and a project's Notifications (`?place=settings&item=notifications`) now, and an `also`
field of other words a page is found by ("tokens" for MCP and access, "passkeys" for Account,
"flows" for a project's Previews), matched but not shown; a page's own name still ranks first.

## ⌘K kept in step (#2281)

`conventions.test.ts` fails on an app route without a parameter that is neither one of `lib/jump.ts`'s
`PAGES` (exported now) nor in its `NOT_IN_PALETTE` with a reason. On main's pages it listed 16:
People, Chat identities, Connect a machine, Shared threads, Storage's IAM, accounts and API, and
the queues' pages, which are ⌘K places now. Left out with why: pages only a link opens (an alert's
Acknowledge, a preview's note and visit, Deploy to roll, storage's IAM sign-in) and the bots'
pages (`botJumps`).

## Every tab names what's open (#2283)

Thirty-two pages' titles after their data loads. A project's secrets said "Secrets" without the
project ("Secrets · shop" now, as its other tabs), Home said "Dashboard" beside its Home heading
("Home"), and a repo's `/commits` was a 404 (it goes to the default branch's history now, as
GitHub's does). Every app and repo route sets a title in its `head`, so no rule is needed. iPhone
safe areas need nothing either: without `viewport-fit=cover` iOS keeps the page inside them.

## Reduced motion, everywhere: honoured

Fifteen pages and five popups with reduced motion on (`/tmp/polish-tour/motion.mjs`,
`motion-pop.mjs`): no `requestAnimationFrame` loop anywhere (the canvases draw a still frame), and
the only running animations are `scroll-fade-x` (a scroll-driven fade, no duration) and the New
project sheet's 150 ms colour fades on its fields (colour, not movement). Nothing to change.

## Home says what needs you (#2286)

Linear's Inbox gathers what waits on a person. On roll it was spread out: open alerts sat in a
project's settings and unanswered preview notes sat in its Previews. Home's pill row now holds
them, next to what's failing (`lib/home-waiting.ts`):

- **Alerts nobody acknowledged** (danger). One alert gives its words and links to its service in
  its environment, where Conditions show it with Acknowledge. Several go to the project's
  notifications.
- **Previews that need someone** (accent), by the Previews tab's own rule. The pill opens the tab
  on Needs you (`?show=you`).

It makes two quiet GETs per project, and only for projects with a service. Home weighs 885 of its
920 KiB. Access approvals and bots stay where they already show on every page: the header and the
sidebar. Driven on the e2e rolld with a real log alert firing.

## What needs you, from every page (#2288)

The sidebar's project rows now say what waits in each project, as Linear's sidebar counts the
Inbox and Vercel marks a failed project:

- "1 alert open" (danger) comes before agents at work.
- "1 preview needs you" (accent) comes after them.

Home's pills read the same store (`lib/home-waiting.ts`). It asks once a minute while the tab is
visible, when the tab comes back, and right after an acknowledge from any of the three places
that make one. Driven on the e2e rolld: a log alert showed on `/dashboard/databases`, and Acknowledge on
the service page turned the row to its preview without a reload.

## A new alert reaches you in the background (#2293)

The header's approvals already notified the browser when one arrived while roll was in another
tab. Alerts now do too. While the browser may notify, the store keeps asking in the background,
and a new alert nobody acknowledged becomes a notification: its words, the project, and a click
that opens its service in its environment. The first answer only learns what's there, and nothing
is shown while the tab is visible.

"Notify me" asks for the permission in its own row of the project's notifications, for everyone.
"Your notifications" is a signed-in person's email, so the operator never saw a line placed
there.

## The workspace keeps up (#2296)

The projects, their resources and the month's spend were read once per page load, so Home, the
sidebar, the canvas and ⌘K never showed what a teammate, the CLI or an agent made. They're read
again when the tab comes back and once a minute while it's visible; the spend, which is a call per
resource, every five minutes. A read that overlaps a write to the workspace is dropped, so a card
just moved never jumps back. Unchanged data keeps its objects, so nothing renders for nothing.
Driven on the e2e rolld: a database made and placed through the API showed on Home ("12
resources") on coming back to the tab.

## The audit log keeps what you paged to (#2297)

Its 15-second refresh replaced the list with the newest 100, so the older pages opened during an
incident vanished. Older pages are kept apart now and merged under the refreshed newest page, with
nothing lost between them, as a service's deployments are. A component test pages back, adds
events, and counts every row once.

## Postgres does what its API does (#2300)

A branch's panel restores it to a moment in its history, in place, keeping what it held as a
branch of its own, or resets it from its parent (Neon's Restore and Reset from parent). Both ask
for the branch's name, and deleting a database asks for its name, as Redis does. The SQL box says
when it shows 200 of more rows, says that only the last statement's rows show, and shows a cell's
whole value on hover. Driven on the e2e rolld: after a restore to a moment between two writes, the
count read 1. Left: branching from a moment, and replicas.

## Bucket uploads survive a tab change (#2303)

The upload queue lived in the object browser, so Usage or Settings dropped every file that hadn't
started. It's a store of its own now (`lib/upload-queue.ts`): three at a time whatever page is
open, cancel and retry per file, and a leave warning while any is going. Driven on the e2e rolld:
eight 8 MB files, Usage 150 ms in, all eight uploaded.

## The data pages say when they're stale (#2308)

Postgres, Redis, NoSQL and Streams each polled every 2.5 s with a loop of their own, in a hidden
tab too, and a failed refresh only greyed New. One loop now (`lib/use-poll-loop.ts`) waits while
the tab is hidden and refreshes when it's back: 5 polls in 6 s visible, none in 8 s hidden, one on
return. A refresh the product refuses while the page shows older data says so ("Couldn't
refresh: showing what roll said at 09:41 · Try again"). The review said these pages were silent
when rolld is away, but the shell's line already says that on every page, so the note stays out of
its way.

## A member isn't told a live database was deleted (#2313)

A signed-in person who isn't roll's admin gets 403 `operator_only` from the data products, and
the workspace read it as an empty list. A shared project's cards said "Deleted outside this
project", Home counted them failing, and the products' pages said "Can't reach roll". Every list's
403 now reads "Admins only" on its cards, and that kind isn't offered to make. Any other failure
keeps what was read before (the store re-reads every minute since #2296, so one 500 had flipped
cards to deleted). Each page says "Only roll's admins use Postgres for now". Driven with a
member's refusals played in the browser: 6 cards "Admins only", none deleted, and the quick bar
offered Service and Secret only.

## Deletes that can't be undone ask for the name (#2318)

`confirmAction` takes a `word` the person types before its button works. A stream's, a vhost's,
a queue's with messages and a Postgres branch's delete use it, as every other product's delete
already asked.

## Unsaved edits ask before they go (#2320)

A service's staged variables (edits, new rows, a paste) outlive a tab or environment switch
(`lib/drafts.ts`, memory only). While they or any Save bar's changes are unsaved, closing the tab
asks first.

## Pull requests by tab from the server (#2323)

The repo's Pull requests page and the dashboard's Changes tab asked for the newest 200 of every
state and filtered here, so past 200 an older open one wasn't in Open while the badge counted it.
Each tab asks for its own states now (Open: open, queued and in conflict). Open's count is the
repo's own, and a tab that fills a page says it shows the newest 200.

## Pull requests page and search (#2329)

roll code's changes list takes several states (`open,queued,conflict`), `before=<number>`, a
title search `q` (any case; `%` and `_` as themselves) and `limit`, and code MCP's `list_changes`
passes them on. The repo's Pull requests page asks once per tab and has Older and a title search.
Gate: code-control's api, mcp, coverage_map and contract tests and clippy. The full
`pnpm test:code` in a fresh target hit the 50 GB disk guard. Not driven: the e2e rolld predates it.

## Review requests reach the reviewer (#2335)

Nobody was told a pull request waited on their review until they opened the repo. roll code now
answers `GET /v1/code/review-requests`: the open changes asking the caller (an agent token: its
agent) about their current head, across the repos they still read (GitHub's
`review-requested:@me`). Home says them: the first two by name, then how many more. Gates:
code-control's review, routes, coverage_map and mcp tests, roll-access, rolld's auth test and
clippy. roll-access's tests need more than 1,024 open files: the gate unit sets 65,536.

## Issues and pull requests can be changed once they're made (#2341)

An issue's and a pull request's title and description are edited where they're shown
(`components/code/edit-in-place.tsx`; a failed save keeps what was typed and says why), an issue
closes and reopens from its page, a pull request's description is Markdown on both its views, and a
New issue that fails to save keeps its form. Driven on the e2e rolld as a writer, and as Ada, whom
the server refuses: her typed title stayed with "no write access to acme/web".

## Labels, priority and your own comments (#2345, #2346)

An issue's labels and priority and a pull request's labels are set where they're shown
(`LabelsField`, `PriorityField`), and a person edits their own comment in place and deletes it
after a confirm. The repo frame hosts `ConfirmHost` now (#2346): repo pages' confirms were the
browser's own box. Driven on the e2e rolld as a writer and as Ada.

## Search alert rules from the dashboard (#2348)

A search cluster's Health alerts panel made no rule (it pointed at `roll search alerts create`)
and its test send never said what happened. It has New rule now (metric, comparison, threshold,
window, a name and a signed webhook, its secret shown once to copy), Delete with a confirm, and
each rule's last deliveries, read back after a test send. Slack and Discord targets stay the CLI's
(they name a roll code chat install). Driven on the e2e rolld: a private address refused in the
server's words, a rule that can't fire made and deleted, nothing sent out.

## Tasks, Queues and Storage say "Admins only" to a member (#2349)

#2313's fix for the other data products: the gate's 403 to a signed-in person who isn't roll's
admin reads "Only roll's admins use Tasks for now", not "Can't reach roll" or the gate's raw
sentence over a console that can't work. Storage keeps an IAM policy's deny apart (its own words).

## Staged variables really survive a tab switch (#2351)

My #2320 kept a service's staged variables in drafts, but the Variables tab's load effect reset
them on every mount, so only the paste box survived (the one thing its test checked). The effect
leaves the drafts alone now, and a service's Settings keep their unsaved form too, rebased on what
rolld has, with a leave guard. A component test adds a variable, remounts, and finds it.

## The canvas and project settings follow the caller's role (#2352)

A viewer or developer was offered every write on a project's canvas and settings, each refused
with the project's id. Only its admins and owners arrange the canvas now: everyone else gets a
locked board (`Board`'s `locked`), no Remove, no Add, and one line naming their role; settings
offer rename to admins and Delete to owners. Driven as Ada, a developer, and as an admin.

## A token's limits from its page (#2354)

The checkup's "Give it an expiry", "Limit addresses" and "Limit its rate" opened a token page that
could do none of them. It has a Limits panel now (`token-limits.tsx`): when it ends (a new length
from now within the token policy), the addresses it's used from and its requests a minute, only
what moved sent. Driven: 30 days, one address and 120 a minute read back from the server.

## Irreversible actions confirm (#2355)

Turning a person off (their handle typed), making them admin, a preview environment's secrets (its
slug typed), a passkey, an SSH key, an identity provider and an audit sink each say what ends
before they go. Not driven: People shows only to a signed-in admin account.

## A secrets environment keeps up, and its deletes check the version (#2356)

Its keys, folders, open requests and imports are read again quietly when the tab comes back and
once a minute, and a row's and a batch's delete carry `if_version` as edits do. Driven: a
teammate's new key showed on return, and deleting a key changed underneath was refused with the
server's "changed since version 2" words.

## A new token says what it is; approvals read names once; the CQL console keeps its text (#2358)

A new token's page said "ready" for a decoy and for one waiting on an admin; it says which now.
Approval cards share one read of the resources they name (each read the whole inventory), and
NoSQL's console keeps what was typed across a tab switch.

## A service's log filters ask the server (#2359)

Level, Stream, Deployment and Instance thinned the last 500 lines in the browser. They follow the
log narrowed on the server now (the route takes them, followed too). Driven: stderr re-followed as
`?follow=1&tail=500&stream=stderr`.

## An invite waiting on you is on Home (#2360)

A pending invite showed only in ⌘K. Home says "You're invited to shop as developer", going to the
invites page (the email's link accepts it). docs/members.md's Not yet loses the badge.

## Sign-in on the way to a consent comes back to it (#2362)

A code token's sign-in from an OAuth consent or a device page went to `/signin` and landed on
Home, leaving the client waiting. The page it came from is kept for 15 minutes (`/oauth/` paths
only, `lib/return-to.ts`) and the sign-in goes back to it; consent and device clear it when they
open. Not driven signed out: the e2e rolld is open, so tested (`return-to-stash.test.ts`).

## The free plan says so (#2363)

Billing, Home's panel and the sidebar said "capped" on a free plan as though something were wrong.
They name the free plan and its limit, with Upgrade going to `#plans`.

## A preview's data asks before it goes (#2364)

Reset all, a resource's reset, a restore point's Restore and its delete each ran on one click,
with nothing to undo them. Reset all asks for the preview's name, as its Delete does; the others
confirm in roll's dialog, naming what's lost.

## An issue's assignee from its page (#2366)

The page showed who answered for an issue but only let a writer hand it to a bot. Its writers
assign it to themselves, to anyone in the repo's people list (filtered as typed, ↑ ↓ Enter),
reassign or unassign it; the bot list under it filters too. Driven as Ada: Assign to me and
Unassign sent `{"assignee":"ada"}` and `{"assignee":null}`. The list's filter, focused where it
first landed, scrolled the page sideways at the right edge; it takes focus without scrolling.

## An offline machine's threads say so (#2367)

A thread whose machine went offline mid-run kept saying "Working", kept its busy frame and was
counted in the agents row. `stranded` (agents-store) is one rule: busy, on a machine known to be
offline (an asleep sandbox wakes, so it isn't). Such a thread reads "Offline · was working" in the
list, the board, the canvas, the sidebar and its header, isn't counted or notified, and its
composer says "build-box is offline: run roll agent up there to go on".

## Sign-in is never a dead end (#2368)

The second-factor step has Sign in another way (the half-made session is signed out). Sign-in
options roll couldn't read said "Sign-in isn't set up"; they say Can't reach roll, with Try again.

## What's typed for a bot and a new service outlives a close (#2369)

A message to a bot, its unsaved instructions (with the leave guard) and the New service sheet's
fields are drafts for the tab's life (`useDraft`; `forgetDrafts` once the service is made). The
registry password and the databases it would make are never kept.

## Lists that stopped short go on; org tokens name their owner (#2370)

A bot's Work list pages past 50 (Older), a cron's runs show all after the newest 10, an org's
members narrow as a name, email or role is typed, and an org's tokens say `@handle`, not `usr_…`.

## The sixth review: other threads' week, and phones (#2372, #2373)

Phones first, as the fifth review couldn't render them: 34 pages at 390 px on the e2e rolld
(`/tmp/polish-tour/phone-sweep.mjs`), each checked for anything past the screen's edge. None ran
over; lists, the issues board and the canvas stack. Then a fresh review of the dashboard work other
threads landed this week (agents' model access, pool and sandboxes; previews' sessions; workspace).
- One-click model access and CLIProxyAPI on a sandbox rented a second sandbox on Try again after a
  start that failed, couldn't be left while the sandbox started (up to 5 minutes), and never said
  they cost money. Try again waits for the one rented, Stop waiting leaves it starting, and the
  menu and the rent step say it's billed by the hour, with the price (#2373, tested).
- A saved sessions filter was deleted for the whole project by an × that read as "clear"; it's a
  trash icon that asks, and a filter changed after it was applied can be saved as new. A gateway
  account's Remove asks and says when it fails. Links to a roll project from the agents popup close
  it. New project keeps what's typed, and a project already made, through a close (a retry made a
  second one). A JSON typo in page states or flows' sign-ins says so before roll answers about a
  service named "". A sandbox is never "shared" in a tooltip, and the pool's notice says nothing
  about a machine it doesn't know (#2372).

## A notice for what a menu couldn't do (#2377)

Pinning or unpinning an org's resource, a bot row's Pause, Resume and Start fresh, and a For you
item's Not interested failed silently: the dashboard had no notice outside the agents surface.
`lib/notice.ts` (`showNotice`, `noticeFailed`) and `NoticeHost` (the shell and repo pages; `pop`,
CSS only) say it, an alert for a failure, with an optional action. A hidden feed item comes back.

## The seventh review: the daily loop of running an app (#2378-#2384)

A fresh review of Home, a project's canvas and Review and deploy, a service's page, the project's
Logs and Metrics and a pull request's preview, against Vercel and Railway:
- A deploy started from the header or the Redeploy banner showed nothing on any tab but
  Deployments. A strip under the service's header says its step and since when, with View the
  build log; a failed one while another serves says why; the banner steps aside meanwhile; Review
  and deploy's started rows link to their service (#2378, tested, driven: Building, Deploying,
  gone in 3 s).
- Log lines had no date though a search reads back 90 days: each day's lines are under its date,
  the full time on hover; a preview's log follows its newest line (#2379, driven).
- A failed deploy on a live service read "Running". Its card says "· last deploy failed" (the
  latest row or the API's `deploy_failed`), its sheet links the log, and the alert goes to the
  build log (#2380, tested).
- A crash's Roll back went on one click; it asks, and every rollback names its target by revision,
  message and age, not its id (#2381).
- A spend read that failed summed as $0.00: totals show a floor (≥) and say why (#2382, tested,
  driven).
- Block on a request line says it's the firewall's first rule now, with Undo; removing a Git or
  registry login and moving a service ask first; Review and deploy says "made, but not linked"
  (#2383).
- The project's Logs pause without losing lines and say Live, Connecting or Reconnecting; its
  Metrics read again every 30 s and offer a week (#2384, driven: Resume (5 new)).

## A refused log stream, and the project's Logs search back (#2386, #2387)

A service's Logs tab said "Connecting…" forever when its stream was refused; it counts the tries
("Can't reach its log stream just now: trying again (3 tries)…"). The project's Logs search every
shown service's stored week at once (Enter or Search 7 days), merged by time, with Back to live.

## The eighth review: security, a hidden tab, the keyboard (#2388-#2392)

A fresh review for what a security reviewer, a performance engineer and a keyboard or screen-reader
user would find, and of #2376 (previews' Playwright export):
- A flow exported as a Playwright test wrote a step after its last checkpoint as the step's JSON,
  a typed password included; such steps are named with the value left out (#2388, tested).
- Fifteen hand-rolled polls ran in hidden tabs (roll code's frame, changes, queue, search, NoSQL,
  storage, tasks, CI, snapshots): they read only while shown and at once when shown again, and a
  change page stopped re-rendering its diff every second for a rate it doesn't show (#2389,
  measured: 26 requests in 10 s shown, 0 hidden).
- An action's error (`ErrorNote`, 261 places) is an alert; a row deleted from the keyboard hands
  focus to its neighbour on every page; the file tree's sheet is a modal; two popovers give focus
  back on Escape (#2390, driven).
- Go to file is a combobox: the highlighted result is announced and Tab leaves the list (#2391,
  driven).
- Two field errors are tied to their fields, and Tasks' error is dismissed by a button (#2392).

## Every invalid field says why; a service's month is its whole bill (#2394, #2395)

About 36 fields marked `aria-invalid` point `aria-describedby` at their reason (`useId`, per row),
with a reason line where none showed, each worded from its validator; a conventions rule fails a
new one without it. A service's month on Home, the canvas and the sidebar is every environment's
and its previews' (its project's month, one read a minute), not production's alone.

## The ninth review: the data products' consoles (#2399-#2405)

A fresh review of Postgres, Redis, NoSQL, search, storage, streams, queues and tasks against Neon,
Upstash, Supabase, Confluent Cloud and CloudAMQP:
- Streams', queues' and tasks' copy buttons said Copied before the clipboard answered, beside
  secrets shown once; they're the shell's `useCopy`, and a refused copy says so (`copyOrSay`, also
  seven copies that swallowed a failure) (#2399).
- Postgres's SQL console keeps what's typed per project, keeps a History that never holds a typed
  password (`redactSql`), asks before a DROP, a TRUNCATE or a DELETE/UPDATE of every row, and
  downloads a result as CSV, every row (#2400, tested, driven).
- Postgres's and Streams' failed actions are said where the person is (the shell's notice), and
  their costs read as the customer's price, not roll's AWS bill; autoscaling's "up to" uses the
  server's CU price (#2402).
- A topic's tail starts from the last 50 of each partition, new records only, the beginning or a
  time (the tail's `from`, which the drive showed `offset` isn't), keeps 200 and opens a record
  whole (#2403, driven).
- NoSQL's CQL console asks before a DROP or TRUNCATE and its history keeps no password (what was
  kept is rewritten); Redis asks before FLUSHALL or FLUSHDB; a scan cut short says so (#2404).
- Tasks' Dead letters and Events load more past the server's 1,000 by cursor (#2405).

## Connect, consumer groups and key edits (#2408-#2410)

The ninth review's last items. Postgres's Connect gives the lines for psql, Node.js, Python, Go and
Prisma with the branch's URI (masked until revealed, copied whole) and Copy as .env (#2408, driven).
A stream's consumer groups show their state, consumers and lag, a group's per-partition offsets,
and reset (to the beginning, the end or a time) and delete, both asked first (#2409, driven: lag 6
to 0). Redis's key browser adds a string key (never over one that's there), edits a string's value
keeping its expiry, and sets or removes any key's expiry (#2410, driven; the drive caught a new key
lost to the page's first scan finishing after it).

## The tenth review: public pages, CI, bots' settings (#2415-#2420)

A fresh review of what nine hadn't reached, against GitHub, Linear and Vercel:
- Signing in from a public page came back to the dashboard and the star was never made: Star,
  Follow and the header's Sign in carry `return_to` (server-rendered, `useSigninHref`), a failed
  star or follow says so, and four copy buttons the honest-copy pass missed tick only when the
  copy worked (#2415).
- A bot's name or role that failed to save kept neither the text nor the reason; a budget of
  "12.5.3" removed the cap and 500 minutes saved as 240. The text and the reason stay, and a
  budget it can't read says so and saves nothing (#2416, tested).
- A failed CI run opens at its first error, and Errors steps through each line that reads as one
  (#2417, tested).
- A ref picker, the shares list and a terminal's close said nothing when they failed (#2418).
- A run page told every reader its provider cost, roll's markup and the node: they're its writers';
  commits say committed, not landed; bots' radio groups take the arrows (#2419).
- A repo has a Branches and Tags page, each ref with its latest changeset, served for visitors
  (#2420, driven).

## The eleventh review: ⌘K, failed reads, members (#2423-#2428)

What the tenth hadn't reached, against Linear, Vercel and GitHub, while the disk kept Rust builds
off (dashboard-only fixes):
- ⌘K's Ask scripted an answer when nothing matched: it asks the agents now, the goal composed on
  the shown owner's canvas (#2423, tested).
- An organisation's members, a person's sessions and a project's members and invites read as
  empty when their read failed. They say it with Try again, and signing out (one browser or all
  the others) says when it fails (#2424).
- ⌘K reaches an organisation: its page, settings, members and billing, and switching to it or
  back to your own (#2425, tested).
- Billing read a failed statement as nothing: the Spend card vanished and the failed months
  dropped out ("No past months yet"). Both say it with Try again, a list that's partly read says
  how many months it's missing, and signed out, Sign in is a link back (#2426, tested).
- A project's Members page has its History: who joined, left, was invited and changed role,
  newest first, each a sentence naming who did it (a person gone too, the operator, a token),
  Older reading back. The events feed was never read (#2427, tested).
- A developer's environments are picked from the project's own (a pattern still typed) and saved
  by Save, not on blur; a role change says so with Undo; Revoke names the invite (#2428, tested).

## Calls the dashboard never made (#2430-#2437)

A scan of every `lib/*-api.ts` for a call nothing in the dashboard makes turned up 43 (each
client's methods against every other file). The ones a person reaches for first:
- A secrets registration's credential is replaced in place (a GitHub App's private key, a
  directory's bind password, a Snowflake admin key, an Atlas client secret): roll tries the new one
  first, so a refused one keeps the old and says why (#2430, tested). Before, a leaked key meant
  deleting the registration, refused while anything used it.
- A secrets folder is deleted from the environment's menu (its name typed first when it holds
  anything), and a sync is edited in place, its kind and source locked (#2431, tested).
- A task schedule is edited in place: its target sent only when it changed, over the request it
  had, so headers and retries stay (#2432, tested).
- A repo's star count is the split button's other half and lists who starred it (#2433, tested).
- Tasks' Messages cancels every waiting message a queue or label names; all of them only once
  `cancel` is typed (#2434, tested).
- A search judgment list is deleted (#2435, tested); a secrets lease is renewed (#2436).
- An intermediate CA made from the CLI is finished here (its CSR copied, the signed certificate
  and chain installed and checked), and a root is renewed, with a new key or the same (#2437,
  tested).

## The rest of the scan (#2439-#2445)

- An SSH CA signs a key someone already has: a person's for the logins it allows, a server's host
  key for its names, the certificate and known_hosts line to copy. A private key pasted by mistake
  is refused in the browser before it's sent (#2439, tested).
- A transit key's rotation schedule is chosen per key; a period set from the CLI stays its own
  option (#2440).
- A repo's settings have its CI usage for its managers (an org repo's admins who don't manage the
  org saw none), read once the section opens (#2441), and start roll CI's carried state again
  (#2442).
- A TOTP key checks a code from an authenticator app against its seed, yes or no, for whoever may
  write it (#2444, tested).
- A protected environment's All change requests page back with Older: they stopped at the newest
  200 (#2445, tested).

## Routes no client had (#2447)

The second scan read every route in the products' contracts (docs/code/http-api.md,
docs/apps/http-api.md, docs/packages/http-api.md, docs/queues/http-api.md, docs/secrets.md,
docs/workspace.md, docs/members.md, docs/billing.md) against every dashboard client. One a person
reaches for had none: an issue's blockers. An issue's sidebar says what it's blocked by, each with
its state; writers add one by number and take one off, a refused cycle said (#2447, tested). The
rest are wire protocols (OCI's `/v2`, ACME, OCSP, the queues' consumer API, the platforms secrets
syncs call), webhooks and runners' calls, the operator's quotas and an email's unsubscribe link.

## The thirteenth review: today's work read again, and reviewing a long pull request (#2449-#2451)

An independent read of #2423-#2447 for bugs, contract mismatches and races (no credential leak
found; the replace, SSH and TOTP flows were checked for one), fixed in #2450:
- A secrets folder's delete judged "empty" from the list on screen, which can be the previous
  folder's while it reloads, unread, and never shows other people's personal values: it always
  asks the folder's name now.
- Editing a schedule's URL dropped a binary body (`body_base64`, set from the API or CLI): kept
  unless the body was edited (tested).
- The sync edit offered on an internal kind the server won't edit; a late Older page of change
  requests could land in another tab or environment; member history's Older could double a page.
- TOTP's Check says five wrong codes lock that key's checks for 15 minutes, a service's too.

Against GitHub's pull request review: a file is marked Viewed, folds, is counted and remembered
per pull request in this browser, and says when a newer revision changed it (#2449, tested); a
diff of three files or more lists them under Files, each a jump (#2451, tested).

## Today's work driven (#2453)

The day's PRs on a real rolld (built from main 986ba54680), desktop and phone: Blocked by, Viewed,
the repo settings' CI usage and reset, member history and a schedule's edit (its PATCH sent only
the cron and time zone) worked as built, and nothing scrolls sideways at 390 px. Fixed (#2453): an
unlabelled pull request showed a bare "None" under its title (now "Add labels" to a writer), Blocked
by sent the issue's own number (now refused before asking), and a schedule's edit kept the hidden
Id field's empty column. Seen for other threads: previews' note crops fetched four times each and
404, and an issue's `…/goal` 404 (its contract's "none") in the console.

## Today's surfaces through axe, and review keys (#2455, #2456)

axe (WCAG 2.1 A/AA, both schemes) over a pull request with Files open, an issue with Blocked by,
members with a developer's environments open, a schedule's edit, repo settings' CI usage and
runners, secrets and branches: one failure, on every page with the projects sidebar in light: its
"1 preview needs you" was 10.5 px accent text on the selected row, 4.37:1. It reads as "agents
working" does now, an accent dot and the row's own colour (#2455); all clean after. The star's
stargazers card costs the repo frame a shared 5.4 KB chunk (`follow`) and the hover card's 3.8.
A pull request's diff takes GitHub's review keys: j / k between files, v to mark the one at the
top Viewed (#2456, tested).

## Weight since 12-07, and asking a reviewer again (#2459)

Both scans again on main after the other threads' day: no new call or route without a client. The
weight against main of 12-07 (986ba54680; its dashboard routes were `routes/app/`), both built
with `--sourcemap --manifest` and counted by source: the entry went 533 → 468 KiB and Home 893 →
876 (`automations-ui` off Home, −20.9; `ask.tsx`, −6.1; the brand marks moved, not grew). Code
browsing next to GitHub's has the permalink, raw, download, blame, line links and an outline
already. A reviewer asked about an older revision dropped out of the review panel after a push:
they're listed apart now, with a ↻ that asks them again about this revision (#2459, tested).

## Templates, and what a person misses most (#2465, #2466)

The issue paging branch is a draft PR now (#2465), its Rust gate still waiting for 70 GB of free
disk. On top of it, #2466 (tested): a new issue starts from the repo's issue templates as GitHub
reads them (`.github/ISSUE_TEMPLATE/`: Markdown with front matter, and issue forms turned into the
`### label` sections GitHub writes; several are offered first, one fills the form, a title prefix
leaves the caret after it), and an empty pull request description starts from
`PULL_REQUEST_TEMPLATE.md` when its writer edits it. `lib/repo-templates.ts` reads both, with a
small YAML reader of its own (no new dependency).

Against GitHub's and Linear's issues: an issue has labels, priority, Blocked by, an assignee, linked
pull requests, editing in place and a conversation. What's missing is about people, and it's all
server work: a review request reaches Home's waiting strip (#2335), but roll tells no one they
were mentioned or answered, assigned an issue, or that their pull request failed or landed
(GitHub's Notifications, Linear's Inbox; mentions reach Slack, Discord and GitHub only through
chat ops); an
issue closes with no reason (GitHub's completed / not planned / duplicate); and nothing takes a
reaction.

## The conversation as GitHub's, and an inbox built (#2469, #2470, #2471)

The inbox is built as a draft (#2469): one row per person per pull request or issue, written in
the same transaction as the comment that mentions or answers them or the assignment that gives
them an issue; read and done are theirs, and a row in a repo they can't read now is never shown.
The dashboard has it at `/dashboard/inbox` (the reviews waiting on you first), a row in the
sidebar with the unread count, and `G N`. Its Rust waits for the 70 GB build floor, in a gate
checkout of its own.

A comment box kept nothing: switching to another issue and back, or a reload, lost what was
typed. It keeps it per issue or pull request for the tab's life now and asks before a reload
loses it, with Write and Preview (#2470, tested). `#12` was plain text, and an issue's number in
a pull request's address was a 404 although they share a repo's numbers: `#N` links in
descriptions and comments, and a number opens the kind it is, both ways (#2471, tested).

## Issue paging, templates and the inbox landed (#2465, #2466, #2469, #2474)

All four merged on 2026-12-11 once the disk had room for their Rust gates. Issue paging (#2465):
each tab asks the server, with Older and a search; its first gate caught a test that assumed
issue numbers, which a repo shares with its pull requests. Templates (#2466) and the inbox (#2469)
as described above; a comment's time is its link, and a link to a comment lands on it (#2474),
which is where an inbox row opens.

Weight: Home was at its 920 KiB budget before the inbox, and the queue bounced #2465 at 921: its
`loaderDeps` named the issue tabs' table, which put it in the route tree every page loads (it
names the keys now). The inbox's sidebar row and count, on every page, took Home to 922; the
budget is 925 for it. What's left on Home is other threads' (agents 25 KiB, bots' sidebar 13,
provider logos 12, workspace resources 14) or needed (`storage-session`: Home lists buckets
through it), so the next page that adds to Home pays for itself.

The gates ran at a load of 85 to 180 all evening: cluster, sandbox, bot and two previews tests
failed by timing in runs and passed alone on the same head (`RUST_TEST_THREADS=2` keeps them
steady under load). `roll-previews`' `saved_session_filters_are_their_projects` orders two filters
saved in the same millisecond by time alone: a tie, the previews thread's.

## The inbox finished, and reviewed (#2485, #2490, #2494)

A pull request landing, closing or failing a check reaches whoever opened it (#2485: a change keeps
`opened_by`, the person through the API or a push's pusher), and a comment on its diff reaches the
people it mentions, the thread's people and its opener (#2494; roll's own comments, not a host's
synced ones). An independent review of the merged inbox found six problems, fixed in #2494: anyone
could fill a person's inbox with mentions from a repo they can't read (rows they could neither see
nor clear, which emptied their list); a mention now reaches only people who read the repo, and the
list reads on past rows it can't show. Done listed done rows in the browser and could page forever
(the server lists them now); closing your own pull request, or a closed one again, was news; an
automation's token counted as its person; Mark all read marked rows that came after the page; a
reply hid an unread mention. A deleted repo's rows go with it.

Main was red from #2479 on: `webhooks.rs::a_comments_life_reaches_webhooks` took the first edit it
saw for the person's, and the bot's own edit of its tracking comment now comes first. #2490 makes
each wait name its event.

## Your work across repos, and suggestions in one revision (#2498, #2501)

The inbox has two more views (#2498): Pull requests, the open ones a person opened (`opened_by`)
in every repo they read, and Issues, the open ones given to them (`GET /v1/code/me/changes`,
`/me/work`; GitHub's Pull requests and Issues pages, Linear's My issues). A reviewer's suggestions
apply as one revision (#2501, GitHub's "Add suggestion to batch"): Add to batch beside Apply, a strip
above the files to apply them together; the server applies each file's from the bottom up, refuses
two on the same lines (409), resolves every thread, and the single apply is a batch of one.

The gates passed but for `roll-previews`' `saved_session_filters_are_their_projects`, which orders
two filters saved in the same millisecond by time alone and failed in four of them (on main too):
the previews thread's tie to break. #2501 first failed CI's `web` on a test's type that
`apps/dashboard`'s own `tsc` doesn't check: run the repo's `pnpm typecheck` before a push.

## Why an issue closed, and reactions (#2504, #2506)

An issue's one Close set it `closed`, so a finished issue read as not planned and sat in the wrong
tab. It closes as completed (`done`), not planned (`closed`) or a duplicate of #N (closed, with a
comment saying which, its #N a link) now (#2504, dashboard-only). Reactions (#2506): GitHub's eight
on a pull request, an issue or a comment of their conversation, from anyone who reads the repo,
once a kind per person, one read a page; chips under the conversation's heading and each comment,
a picker on `pop`. Their people are in the order they reacted: times kept in milliseconds (a test
caught the second's tie the previews test has).

## An issue's author and duplicate, a pull request's branch (#2512, #2517)

An issue names the person who opened it (`author`, from `opened_by`, set when a person creates it
through the API: "ana opened it 2 days ago" on its page, "by ana" in the list) and closes as a
duplicate of #N as a field (`duplicate_of`, which closes it unless a state is given and reopening
drops; the `update_work` tool takes it), not a comment (#2512). A pull request names the branch it
came from, "wants to land this on `main` from `feature/x`", and its public page `feature/x → main`
(#2517): the API had `branch` all along; the dashboard's type didn't.

The pull request page is at 1,119 of its 1,120 KiB: the next thing on it pays for itself.

## A blocked mark, archives, and a flake that failed every gate (#2519, #2520, #2522)

An issue list marks the issues that wait on others still open (`WorkItem.blocked`, counted where an
issue's people and changes are read; #2519, Linear's). A revision downloads as a zip or a tar.gz
(`…/archive/{rev}.zip`, GitHub's Download ZIP in the repo's Clone panel; #2522): streamed as it's
built through a channel of 256 KiB chunks, a 413 past 100,000 files or 2 GiB, `.`/`..` paths left out,
symlinks kept as symlinks.

The dashboard's vitest passed every test and exited 1 on "reading 'config'" at `canResolve` in a
third of loaded runs: `agents-mac-click.test.tsx` rendered a terminal, whose `import("@xterm/xterm")`
outlived the test. It stands in for the terminal now, as two other agents tests did (#2520; a module
that throws on import proves which test starts it).

Left for chat ops (agents' area), and still failing alone at a load of 14 on 12-12: `code-control/tests/chatops.rs::rollie_streams_a_bots_answer_and_stops_it`
times out at its first "the stream" in two runs of three on main, at a load of 20 too: the bot's first
words never reach the fake Slack. The follower streams a turn's words once the turn has its run, and
reschedules itself with a compare-and-swap on `chat_actions.next_at` (`Handled::Again`, which does
nothing when the swap misses); the test logs nothing to tell which.

## Link previews, served comments, and releases (#2526, #2528, #2530, #2533)

A link to a repo, a pull request or an issue unfurls as a large card (#2526, GitHub's): one renderer
(`lib/og-card.tsx`, satori and resvg) draws it and agents' share card. The three image routes read as
a crawler does, anonymously, so a private or missing repo's card is one generic card that names
nothing, and a private repo's pull request is never read. A pull request's or issue's preview
describes it by its own body (`excerpt`), not the repo's description. A person's or org's card
(#2530) is `/opengraph-image/{owner}`, under the reserved name: `/{owner}/opengraph-image` would hide
a repo of that name. It counts the public repos the anonymous read lists, never `repos_count`.

A public issue's comments are in its served page (#2528): the server's issue read takes them too, and
the conversation starts from them with no loading state, then reads again as the viewer.

Releases (#2533, GitHub's) are a tag with a title and notes; their downloads are the tag's
archives (#2522). A release makes its tag at a branch when the tag is new and never moves one that
exists; drafts are its writers'; "latest" is the newest published that isn't a prerelease; deleting a
release keeps its tag. `/{owner}/{repo}/releases` lists them a page at a time, `/releases/tag/{tag}`
is one (GitHub's addresses), `/releases/new` makes one, and the repo's home shows the latest. Agents
have `list_releases` and `create_release`. A tag on the Tags tab links its release, or offers its
writers to make one (#2538). A `release` event (published, a draft created, edited, deleted) goes to
the repo's stream, its webhooks and automations, promised in the write that made it (#2540).

Main's pull-request page was at its budget (1,120 KiB), so any new route put it over: the release
pages are one splat route whose loader loads with them (`lib/releases-load.ts`), their calls a module
of their own (`lib/releases-api.ts`), and the pull-request page loads a preview's panel (its flows and
`previews-api`) only when it has one: 1,080 KiB now. The repo page is at its 630.

A statement's machine lines name the sandbox each machine runs as (`components/billing/machine-names.ts`:
the owner's sandboxes, read once, their `machine` to their name), its id under the name; a machine
the owner no longer has stays its id. Billing's usage feed carries no names, so the dashboard joins
them, for the people who see the lines (#2543).

## The twelfth review: releases' leaks and races (#2548)

A Fable subagent read the week's surfaces (releases, cards, served comments, the inbox, reactions,
archives, billing names) against GitHub's and Linear's. Fixed here, in releases:
- A draft's `release` events reached every reader's event stream, its notes before publication:
  a reader's stream leaves them out now (`webhooks.rs::a_readers_stream_never_carries_a_draft_release`).
- A bot could make a tag and publish it as Latest through `POST /releases` (git refuses its tags):
  `403 bot_release` on every release write.
- Edits read the row outside the write: two edits undid each other, and an edit of a release just
  deleted answered 200. Read and written in one transaction now (a 404 for one that's gone).
- A draft made its tag at once (announcing the version) and a lost race left a tag with no
  release: a draft remembers its `target` and tags when published; a tag a request made goes again
  when its release isn't stored.
- On a public repo a writer never saw their drafts (pages read as no one): release reads go as the
  viewer once the browser is someone's, and a writer's list reads again on mount.
- An edit's form reopened with the text last saved, overwriting a teammate's fix: saved or
  cancelled, it's forgotten; a prerelease change counts as unsaved.

Checked sound by the review: cards gate on a public repo and read anonymously; served comments,
the inbox's reads and marks, reactions and archives check access first; billing names fall back
to the id.

## The twelfth review's archives and inbox (#2551)

Archives are bounded now: at most 8 built at once on a node, each taking one of its caller's stream
slots (the event streams' limits; a 429 with `Retry-After` past either), and a client that takes
nothing for 30 s ends its download, so a slow reader never pins a blocking thread for good
(`streams.rs::an_archive_download_takes_a_stream_slot`). Whoever opened an issue or a pull request
hears of comments on it, first among the people told (GitHub's and Linear's author subscription).
The inbox pages on `(updated_at, id)` (`before_id`), so rows of one millisecond are never skipped.

Link-preview cards were drawn from scratch on every request (satori and resvg on the server's loop,
about 400 ms): what's on a card is still read on every request, so a repo made private goes
generic at once, but a card drawn lately comes from memory (the last 64, by what's on them) and a
conditional request whose `ETag` matches is a 304 with nothing drawn (`og-card.tsx`'s `cardFor`;
13 ms either way against a stub API) (#2552).

A tag a release makes (or takes back) is a `push` event, as a git push of it is, so webhooks and
automations keyed on tags hear of a release's. An archive leaves out a path with a `\`, a NUL or a
drive letter (an extractor on Windows reads them as directories) and holds a path a pushed tree
repeats once (#2557).

A private repo's archive downloads (a release's source code, the Clone panel's Download ZIP) were
plain links, which carry a session's cookie but never a token: someone reading with a token got a
404. They fetch with the token and save from memory now when the browser has one and the repo isn't
public (`components/code/download-link.tsx`); a public repo or a session keeps the plain link
(#2559).

## Muting a thread, and the inbox's filters (#2565)

A person mutes a pull request or issue (GitHub's Unsubscribe; `PUT|DELETE …/{changes|work}/{id}/mute`):
while muted only a mention of them writes their row there, and their row stays as it was. The inbox
lists only unread rows, one kind of cause (mentions, replies, assigned, or their pull requests'
outcomes) or one repo on request, and each row says whether it's muted, with a bell to mute it there.
A pull request's and an issue's own page has the same mute in its side column, under
Notifications (GitHub's; #2566).

The inbox is triaged from the keyboard (GitHub's and Linear's: `j`/`k` move, `o` opens, `e` done,
`u` read or unread, `m` mute), a read row goes back to unread (`POST /v1/code/inbox/unread`, by
id), and the list reads again when the tab comes back, unless an older page is open (#2573).

A release holds uploaded files (GitHub's release assets): `POST …/releases/{id}/assets?name=` streams
the body to object storage as it comes (2 GiB a file, 100 a release, one name each), a download is
counted, a draft's files are its writers', and deleting the release takes them. The release's card
lists them above its source code, with an upload for its writers (#2577).

## The thirteenth review (#2580)

A Fable subagent read what landed after the twelfth (release files, releases' fixes, the inbox's
mutes, filters and triage, archives, cards, token downloads). It found no reader seeing what they
shouldn't. Fixed here:
- An archive left a pushed tree's `a/x` in beside a symlink `a`: an extractor that follows the
  link writes outside its folder. Nothing under a file or symlink goes in now
  (`archive.rs::nothing_under_a_file_or_symlink`).
- Deleting a repo left its releases and their files (rows and bytes) for good, and people's mutes:
  they go with it now.
- Uploads at once each passed the 100-files check, and a repo's files had no ceiling: both are
  checked again in the insert's write (10 GiB a repo), and an upload takes a stream slot.
- "Mark all read" marked rows the filter on screen hid: read and done take the list's filters.
  Done has an Undo (`POST /v1/code/inbox/undone`).
- Enter on a focused button opened the selected row instead; the triage keys acted in the other
  views; the selection was a position a re-read moved. Enter is the focused control's, the keys
  are the inbox's and Done's, and the selection is the row's id.
- A release's file went in one click: it asks first. A non-ASCII name came down dashed: the
  download carries `filename*`. Mark unread shows at phone width.

Left, ranked on Next: a sweep of release files left by a dropped upload or crash; a stable download
by tag and name (`/releases/download/<tag>/<name>`, `latest`), `Range` and a checksum; uploads with
progress, cancel and a leave guard; a token reader's large private download held in memory.

A release file's row now comes before its bytes and goes after them (`state`: uploading, ready,
deleting): a dropped upload or a crash leaves a row, which the repo's next upload sweeps with its
object after an hour, never an object no row names. Two uploads of one name no longer both store
their bytes before one loses (#2584).

## Release files: links that stay, resumes and a checksum (#2587)

GitHub's release files have a link that never changes (`/releases/download/<tag>/<name>`, and
`/releases/latest/download/<name>` for whatever is newest), a SHA-256 beside each one, and
downloads that resume. roll's had none of the three: a file's link held its id, so an install
script had to look the release up first, and a download that broke started over.

- `GET /releases/download/{tag}/{name}` and `/releases/latest/download/{name}` serve a release's
  file by its tag (which may hold `/`) and name; a draft's only for its writers. The release card
  links each file that way, so a copied link keeps working.
- Each file keeps the SHA-256 of its bytes, hashed as they stream in (`digest`, as GitHub names
  it), shown with a copy button beside the file.
- Downloads answer one `Range` (206, 416 past the end), `If-Range`, and `If-None-Match` (304)
  against an ETag that is the file's SHA-256. Only downloads from the first byte count.

## Uploads you can watch and stop (#2589)

A release file went up with nothing but "Uploading…" on a disabled button: a 2 GiB file gave no
sign of how far it was, there was no way to stop it, and closing the tab dropped it silently.

- Each file shows its name (which of how many), a bar and how many bytes are up; Cancel stops it
  and the files after it, and keeps the ones already up (the server drops the partial one).
- Closing the tab while a file goes up asks first. Moving to another page in roll lets it finish:
  it's on the release when you come back.
- The upload goes through XHR, which reports progress (fetch can't), with the same session, token
  and CSRF header as before.

## A token reader's download, written as it comes (#2591)

A plain link carries a session's cookie, never a token, so a browser that reads a private repo with
a token fetched the file itself and held all of it in memory before saving (up to 2 GiB), with no
sign of how far it was.

- Where the browser can write a file as its bytes come (Chromium's save picker), the download asks
  where to save it and writes it there as it streams, never held whole. Other browsers still save
  from memory. The answer comes first, so a refusal (401, 404) never makes a file; closing the
  picker cancels, and one that fails midway is discarded.
- The link shows a percentage while it goes, from the answer's length.
- A signed download link (GitHub's way) was weighed and left: it's a new credential in URLs to
  serve token readers alone (sessions stream natively through the plain link). The save logic
  stays a static import: a lazy chunk makes every page heavier on the weight check, not lighter.

## A private repo's bytes stay out of shared caches (#2592, #2594)

The fourteenth review found it. Cloudflare sits in front of api.roll.sh and caches by a URL's
extension, with no cookie in its key. roll code's answers mostly set no `Cache-Control`, and a blob
at a full changeset id said `public, max-age=31536000, immutable` whatever the repo. So a private
repo's `…/archive/v1.zip`, `…/blame/main/app.js`, release file or immutable blob, read once with a
session, could be served from the edge to anyone asking the same URL.

- Every roll code answer without its own `Cache-Control` now says `private, no-cache` (one layer
  on the router, so a new route can't forget it).
- A private repo's blob at a full changeset id is `private, max-age=31536000, immutable`; only a
  public repo's is `public`.
- The dashboard's own pages had it too, and that one was live (the watchdog saw a `HIT` on
  roll.sh): `start.ts` now gives every page and server function `private, no-cache` (#2594). A
  cached page held no private file: server rendering reads repos anonymously, and a private
  repo's pages read in the browser. What leaked was the shell, a signed-in hint and the CSP nonce.
- Other products behind api.roll.sh have the same exposure where a path ends in a name a person
  chose (a bucket's object through the control plane, for one). That's their threads' to fix, and
  the watchdog was told.

## The fourteenth review's bugs in release files (#2596)

- The sweep took any upload still streaming after an hour (a 2 GiB file on a slow line) when
  another upload to the repo ran it: the file failed at its last byte. An upload is live on its
  node while its bytes come, and the sweep leaves it alone.
- A delete whose object delete failed kept the file's name and its place in the limits, so the
  same name couldn't go up again, and nothing tried the delete again unless an hour passed and
  someone uploaded. A 'deleting' row now gives up its name and place at once, and the next upload
  finishes it.
- A HEAD (`curl -I`) and a request for one byte each counted as a download and opened the object.
  Only a download of the whole file counts, and a HEAD opens nothing.
- A file too big was refused only after its bytes came (a 3 GiB file uploaded for minutes, then
  failed as a network error). `Content-Length` is checked first, against the file's limit and the
  repo's room, and the page refuses a file over 2 GiB before sending it.
- One refused file stopped the rest of a batch, and the error didn't say which. Each file goes on
  its own now, and the error names each one that failed. Edit and Delete wait while files go up.
- Checked and not a bug: the inbox's unread count can't count a row whose subject is gone, as
  changes and issues are only deleted with their repo, which deletes its inbox rows.

## Reviews in the inbox (#2602)

The fourteenth review's first completeness gap: GitHub's inbox is where "review requested" and a
reviewer's verdict arrive, and roll's inbox had neither (the inbox page lists the pull requests
waiting on you at its top, but nothing counted or kept them).

- Asking a person for a review writes their row (`review_requested`, from whoever asked; never
  for asking yourself, and only for a person who reads the repo), in the request's own write.
- A review given on roll of a pull request you opened writes your row (`reviewed`, from the
  reviewer: a person, a bot, or roll's own reviewer). A review synced from GitHub or another host
  told you there, so it writes none.
- An unread review request isn't overwritten by a later reply. The filter has Review requests, and
  Your pull requests takes reviews too.

## Release files past 100 MB on roll cloud (#2597)

Cloudflare in front of api.roll.sh refuses a request body over 100 MB, so on roll cloud a release
file over that never went up, whatever the 2 GiB limit said: the browser saw a refusal with no
CORS headers and showed "roll couldn't be reached".

- A file over 64 MiB now goes up in parts: `POST …/assets/uploads` holds its name and size in the
  limits, each part is its own `PUT …/parts/{n}` (any order, sent again if it failed), and
  `POST …/complete` checks every part is there at its length and lists the file. Each part is its
  own object; downloads stream the parts in turn, ranges across them included.
- The dashboard sends the parts one after another, sends a part again twice when roll couldn't be
  reached, shows the whole file's progress, and deletes a file it stopped or that failed, so the
  name is free again (a file still going up may be deleted now).
- The SHA-256 is carried part to part while they come in order, so finishing reads nothing again
  inside Cloudflare's 100-second answer limit. Out of order, finishing reads the parts once.
- Each part renews the file's hour before the sweep may take it, so a slow upload in parts is
  safe however long it takes, as long as a part arrives each hour.

## `roll code release` (#2603)

GitHub's `gh release` is how CI publishes a build: roll had no command for releases, so a script
had to call the API with curl, and nothing checked a download's bytes.

- `roll code release list|view|create|upload|download|delete|delete-file`. `create` takes the
  notes from `-n`, a file or stdin, a target for a new tag, draft and prerelease, and files.
- A file past 64 MiB goes up in parts (#2597), a part sent again twice when roll can't be reached;
  one that fails is deleted so its name is free.
- `download` takes the latest release or a tag and `--pattern` (`*`), checks each file's SHA-256
  against the release's `digest` before it's renamed into place, and never writes over a file
  without `--clobber`.

## Generated release notes (#2607)

GitHub's release form has Generate release notes: the pull requests merged since the previous
release, who made each, and first-time contributors. roll's form left the notes to be typed.

- `POST /releases/notes {tag, target?, previous?}` walks first-parent history from the tag (or
  where it'd be made) back to the previous release's tag, and lists the pull requests that landed
  there, newest first, each with who landed it and its number; then what landed without a pull
  request (at most 50 by name); then the people whose first pull request it is, and the range. It
  looks back at most 1,000 changesets and says so when it stops short. Nothing is stored.
- The form's Generate notes button puts them after whatever is written already.

## Watching a repo's releases (#2610)

GitHub's Watch → Releases puts each new release of a repo in your notifications, the way people
follow a tool they depend on. roll had nothing that told anyone of a release.

- Watch releases on a repo's Releases page (anyone signed in who reads it). Each release
  published (made so, or a draft published) writes a `released` row to each watcher's inbox, in
  the publishing write, never to whoever published it; a watcher who no longer reads the repo
  gets none. The newest 1,000 watchers are told.
- The inbox shows a release by its tag, opens its page, and has a Releases filter. A release row
  has no mute: unwatching is that.

## Subscribing to a pull request or issue (#2617)

GitHub's sidebar lets anyone Subscribe to a thread they haven't taken part in. roll's only had
Mute: to follow a pull request you had to comment on it.

- A pull request's and an issue's Notifications are three choices: Participating (the default:
  mentions, replies where you took part, what happens to it), All activity (subscribed: every
  comment there, and its landing or closing), Mentions only (muted). Subscribing unmutes and
  muting unsubscribes.
- `PUT|DELETE …/subscription`, and `GET …/mute` answers `subscribed` too. A subscriber hears of a
  comment after the conversation's people, within the same 100, and of a pull request landing or
  closing as `subscribed` ("A pull request you subscribe to landed").

## The fifteenth review (#2631)

A read-only review of release files in parts, the release CLI, generated notes, watching
releases, reviews in the inbox and subscriptions found no authorization leak. It did find these,
fixed here:

- A part retried while its first try was still arriving could land after the file was finished and
  delete a part of it, leaving a listed file whose download broke midway. Finishing now marks the
  file 'completing' and waits while any part is going up (409 `parts_in_flight`), and a part only
  ever deletes its bytes when the file is gone. The count of a file's requests going on was a set,
  so two parts at once let the first to finish clear the other's hold; it's a count now.
- A part sent twice, or two at once, could leave a digest of bytes that aren't the stored ones; one
  that failed threw the carried hash away, so finishing read 2 GiB again inside Cloudflare's 100
  seconds. Such parts now taint the carried hash (finishing reads the parts once), and a failed
  part leaves it as it was.
- Generated notes started at the newest release by date. A hotfix released from a branch isn't in
  main's history, so the notes listed up to 1,000 changesets and said the hotfix was "further
  back". They start at the nearest release in the tag's own history; asking for one outside it is
  a 422.
- A release deleted or made a draft again left its watchers' inbox rows: the badge counted rows
  the list hid. They go with it now.
- The 1,000 watchers told were the newest 1,000 watch rows, read access checked after: watchers
  past them, or ones who lost access, crowded out readers. Watchers are paged until 1,000 readers.
- A release file named `D:evil.exe`, `CON` or `file:stream` was accepted; on Windows a download
  saved under it could land outside its folder or on a device. Such names are refused.
- Subscribers heard nothing of comments on the diff (the diff's own thread people did); a person
  asked for a review heard nothing more after the request. Both hear now: diff comments reach
  subscribers, and asking subscribes the reviewer unless they muted it.

## Release clients that finish what they start (#2633)

The fifteenth review's client half:

- `roll code release create` with files makes a draft, uploads, then publishes, so watchers,
  webhooks and `latest/download/<name>` see the release only once its files are there. A failed
  upload leaves a draft (the error says how to finish it), not a release a rerun can't make.
  `--generate-notes` puts generated notes after any given, and `roll code release publish`
  publishes a draft.
- An upload answered 429, 502, 503 or 504, or that never got an answer, is sent again up to three
  times, waiting longer each time (`Retry-After` honoured in the CLI), in the dashboard and the
  CLI, a part or a whole file alike. One busy answer no longer loses a 2 GiB upload.

## Renaming and replacing a release's file (#2637)

GitHub renames a release's file in place and `gh release upload --clobber` replaces one. roll had
neither: a misnamed file had to be deleted and uploaded again, and a new build of a file of the
same name was refused.

- `PATCH /releases/{id}/assets/{asset} {name}` renames a file; its bytes, digest and downloads
  stay, and its link follows the name. The release card renames inline.
- Choosing files with names the release has asks first (Replace, Skip, Cancel). A replacement
  goes up under a name of its own while the old file stays downloadable, then the old one goes and
  the new one takes the name. `roll code release upload --clobber` does the same; without it a
  name the release has is refused before anything goes up.

## Releases for agents (#2643)

An agent preparing a release could list releases and create one through MCP, but not draft the
notes or publish a draft: it had to write the notes itself and couldn't finish what it saved.

- `generate_release_notes` (as `POST /releases/notes`) and `update_release` (as `PATCH
  /releases/{id}`: a draft published, its title, notes or prerelease mark).
- Generated notes quote each landed pull request's title, a fork's too: the notes route marks such
  an answer outside, so lockdown withholds it from an agent as it does a fork's change.

## The inbox, live while it's open (#2646)

The inbox read its rows when it opened and when the tab came back: something new that arrived
while you were looking at it didn't show until you left and came back.

- An open inbox looks at the unread count every 15 seconds while the tab shows (the sidebar's
  count looks every minute everywhere), and a count that rose reads the list again: the first
  page only, as coming back does, keeping the row you're on.
- A stream per person would mean telling it from every write that writes a row, in many places;
  the count is one cheap read, and GitHub's notifications page doesn't stream either.

## The inbox past rows in repos you left (#2647)

The list read pages of a person's rows and skipped the ones in repos they can't read now. Five
pages of a thousand was the budget: someone with more than 5,000 rows in repos they had left saw
an empty or short inbox, whatever was behind them.

- The list now works out first which of the repos among a person's rows they read now (a short
  list, from an index on owner and repo), and reads only rows in those. Rows in a repo they left
  are never read, so no number of them hides the rest.

## Picking a tag for a release (#2648)

GitHub's release form picks an existing tag or makes a new one. roll's tag field was free text:
nothing showed which tags there were, and "Made at, when new" asked where to make a tag that
already existed (it stays where it is).

- The tag field offers the repo's tags as you type, and still takes a new name.
- "Made at, when new" shows only for a tag that doesn't exist yet.

## The sixteenth review (#2655)

A read-only review of the fifteenth review's fixes, the release clients, renaming and replacing,
the MCP tools, the live inbox, the inbox scan and the tag picker. Fixed here:

- Generated notes quoting a fork's title set the outside mark, but the MCP layer dropped it for
  every tool but `read_file`: lockdown let the title reach the model. A route's mark now reaches
  any tool's answer, and a test sees lockdown withhold the notes.
- Replacing a file was three requests (a staged upload, a delete, a rename): one failing midway
  left no file of the name and a public staged one, two at once left strays, and the staged file
  needed a slot and room of its own (a full release, or a 2 GiB file in a repo at 9 GiB, couldn't
  be replaced). An upload now takes `replaces`: hidden under its own id while it goes up, it counts
  for neither the name nor the limits, and takes the old one's place in its finishing write.
- A `complete` cut off midway (the tab closed, a proxy's 100 seconds during a re-hash) left the
  file 'completing': retries were 404s and its name held, unseen, for an hour. It goes back to
  going up whenever finishing doesn't end.
- The sweep could delete the bytes of a file finished just after it was read. It claims the row
  in a write first.
- The live inbox read again only when the unread count rose: a new reply on a row already unread
  didn't show. The count answers `latest` too, and the inbox follows that.
- The inbox's repo pre-scan had no bound and the count's differed from it: both take the 1,000
  repos with the newest rows now.
- A release of a tag behind main from the form was refused (it sent the default branch as where
  to make it), fixed in #2648 before it landed.

## A file sent again after its answer was lost (#UPLOAD_KEY)

The clients send a whole file again when roll didn't answer, or answered 504; when the first try
had been stored, the second got 409 `asset_exists`: `create` stopped at a draft with a misleading
error, and the dashboard said the upload failed.

- A whole file's upload carries the client's own `key`, one for every try of it; the same request
  with the same key answers the file it stored. The dashboard and `roll code release` both send one.
  (Parts were safe to send again already: a part sent again replaces itself.)

## The seventeenth review: browsing code (#2665)

A read-only review of browsing a repo against GitHub's: the repo page, the tree, a file, a
selection and its permalink, blame, a file's history, branches, a changeset and code search.
Paths with spaces, `#`, `%`, unicode and branches with `/` round-trip; raw, download, copy path,
the outline and tags in the picker are there. Fixed here:

- A line selection followed you to the next file: the page is kept across paths and read the
  address once. `b.ts` came up with `a.ts`'s lines picked, and its permalink carried them. Each
  file's lines are its own now.
- A README's links took you to a changeset (`/blob/cs_…/…`) instead of the branch you were on,
  and every click after stayed on that snapshot. They stay on the branch now.
- A README's link to a folder (`examples/`) was a 404, as was any `/blob/` address of a folder;
  a `/tree/` address of a file was too. Each goes to the right page now.
- A README link written encoded (`my%20file.md`) was encoded again (`my%2520file.md`): a 404.
- The file tree and `t` never saw a landing until a full reload (they kept what they read per
  branch name). They read at the changeset the page read, so the next page shows the new files.
- `/` searched the default branch from any branch; it searches the branch you're on.
- A file's history rows opened only the whole changeset; each opens the file as it was there too.
- The repo page loaded the owner's whole repository list (and what it pulls in) to draw one topic
  pill: 632 KiB, 586 now (its budget 590).

## The tag picker leaves out released tags (#2663)

The tag field offered every tag, including those with a release already; picking one was a 409
`release_exists` on save. It now leaves out the tags of the newest hundred releases.

## Opening a file asks what it is first (#2670)

Opening a file downloaded all of it before deciding how to show it: a 1 GB binary on a public repo
was a gigabyte through the dashboard's server for each anonymous view (in the browser for a private
one), and an image was fetched twice (once to decide, once to show).

- `HEAD /blob/{rev}/{path}` answers a file's size, type and changeset from its tree entry, reading
  no bytes. The file page asks it first: an image shows from its raw address and a file over the
  2 MB it shows is only said to be large, neither downloaded; only a file it will show is read.

## Two revisions compared (#2675)

The API had a compare (`/compare/base...head`) and nothing showed it: there was no way to see what
a branch would bring before opening a change, as GitHub's Compare page shows.

- `/$owner/$repo/compare/<base>...<head>` (a splat: branch names hold `/`): a base and a head
  picked from the repo's branches and tags (or any changeset), a swap, head's changesets since base
  and their files in the diff viewer. A side that isn't a revision says so instead of a 404, and so
  does a head with nothing base lacks. The branches page has a Compare link on each other branch.
- The API compared base's tree with head's (two-dot): on a branch whose base moved on since, every
  change base made since came back as the branch removing it. It now diffs from the merge base (as
  `git diff base...head` and GitHub do) and names it (`merge_base`); with no common history it's
  base's tree, said on the page.

## Blame goes back, and has an address (#2676)

Blame named who last changed each line and stopped there: a line touched by a reformat couldn't be
followed to the change before it, and blame couldn't be linked to or survive a reload.

- Each run in the gutter has a link to the file's blame just before its changeset (its first
  parent, from the API's new `before`; none where the changeset added the file, so it never leads
  to a missing file).
- Blame is in the address (`?blame=1`, GitHub's blame page): a link or a reload opens it on, and
  switching it (button or `b`) updates the address in place, keeping the selected lines.

## Going to a line (#2677)

A file couldn't be opened at a line short of scrolling to it, and the finder took no line: a stack
trace's `src/app.ts:120` meant finding the file, then scrolling.

- `l` on a file opens a small Go to line box in its toolbar: `120` or `120-140` selects those lines
  (in the address, as a click does), scrolls to them and moves the keyboard to the first.
- The finder (`t`, ⌘K) takes `path:120` (or `:120-140`) as editors do: it matches the path and opens
  the file at that line, a markdown file in its code view where lines are. The `?` sheet lists `l`.

## A file's line numbers are one tab stop (#2680)

Every line number was a tab stop: reaching the toolbar's far side, or the selection's bar (which
came after the table), meant tabbing through 3,000 numbers on a long file.

- The numbers are one roving tab stop: the selection's first line, else where the arrows last
  were. ↑ ↓, Page Up/Down, Home and End move along them, shift with ↑ ↓ extends the selection,
  Enter selects; `?` lists them.
- The selection's bar (Copy lines, Copy permalink, Clear) stays at the window's foot but comes
  right after the toolbar for Tab.

## Compare, bounded (#2684)

The eighteenth review (of #2675-#2677) found the compare page's API doing quadratic work for anyone:
where two revisions meet was found by an ancestry walk per commit of head's own (each walking base's
history since), inline on the request, for any pair a reader of a public repo typed; and the switch
to three dots had taken the interdiff (two dots) from MCP's `compare` and review apps.

- Where two histories meet is now one walk down both at once in generation order (git's
  `paint_down_to_common`, `Store::meet`): each commit read once, at most 5,000 of head's own and
  200,000 in all, off the async runtime. Reviews, the secrets check and the compare all use it.
- `base..head` is the interdiff again (base's tree against head's), and MCP's `compare` takes
  `two_dot`. The answer says why there's no merge base (`merge_base_missing`: no shared history, or
  too far apart to find), caps its files at 1,000 (`files_total`, `files_truncated`) and says when
  its changesets are cut at 250.
- The page says which of those it is ("too far from main to find where they split", "N more
  changed files not shown", "250+"), takes `/compare/feature` as feature against the default
  branch, says an ambiguous prefix in place, and offers the other way round when head has nothing.
  A tag on the branches page links what landed since it (its full name where a branch shares it).

## Browsing, the eighteenth review's fixes (#2687)

- `?blame=1` opens a file in its code view, where blame is: a shared link to a markdown file's blame
  and "Blame before" on one opened the preview, which has none. "Blame before" keeps the reader's
  place (`#L` of the run) and isn't followed by crawlers.
- The finder's `path:40` onto the file already open selects line 40: the selection follows the
  router's address, not only a load or a typed hash (the router's hash is ahead of
  `window.location` when it moves). A line past the end is the last line.
- `b` and `y` with lines selected no longer scroll back to them.
- The finder takes what people paste: `path:12:5` (the column dropped), `path:12:` (grep -n),
  `path#L12-L20`.
- Escape from Go to line gives the keyboard back to where it was.

## A compare says how far behind, and leads on (#2689)

- The compare API counts base's changesets head lacks (`behind`, from the same walk: no extra
  reads), and the page says so ("main has 3 changesets it doesn't").
- A Diff link gives the whole compare as one unified diff (the API's `?format=diff`), and a
  branch with an open change links to it (pushing a branch opens one).

## A release links what changed since the one before (#2691)

- Each published release links "Changes since v1.2": a compare from the release made before it
  (the next card on the list; a release's own page asks for it after it shows). Three dots, so a
  release on a maintenance branch shows what it did since it left, not the main line's work.

## A long file draws only what's near the screen (#2692)

A file showed every row it had (up to 50,000), and each selection step went over all of them.

- Past 2,000 lines, a file's rows go in blocks of 64 and only the blocks near the screen hold
  their rows (the diff's window, `useRowWindow`): a 20,000-line file is about 200 rows in the page.
  The blocks holding the selection and the keyboard's line are always drawn, so a deep link
  (`#L15000`), Go to line, End and the arrows reach lines far down; scrolling and focus wait for
  the line's block.

## A folder says why a last change is missing; Go to line has a button (#2694)

- A folder of more than 200 entries showed no last changes, and entries changed before the
  newest 5,000 changesets showed none, both without a word. The tree answer says which
  (`last_change_limit`: `entries` or `history`), and a line under the listing says it.
- Go to line has a button in the file's toolbar (`#`, "Go to line (l)"): a phone has no `l`.

## A move is a move (#2697)

A file moved (or renamed) showed in every diff as one deleted and one added, its whole content
twice, and blame's way back stopped at the new name.

- A deleted file and an added one holding the same bytes are one `renamed` entry (git's exact
  rename): `old → new`, an R, "Moved without changes", no content. `?format=diff` writes git's
  `rename from`/`rename to`. Empty files aren't paired (a repo has many alike), and pairing happens
  before a compare's file cap, so a pair isn't split by it.
- Blame's "Blame before" follows a move: `before_path` names the file at the changeset before.

## A file's Raw and Download work when read with a token (#2699)

A private repo read with a token (not a session) couldn't follow a file's Raw or Download: a plain
link carries a cookie, never a token.

- Both are `DownloadLink`s now: a public repo and a session keep the plain link (Raw still opens
  in the browser), a token reader's is fetched with the token and saved. Raw is saved too, never
  shown from memory: a `blob:` page is the dashboard's own origin, where a hostile repo's HTML or
  SVG would run (the API serves raw files sandboxed for that). A picture already fell back to
  reading with the viewer's credentials.
- The repo page is at its budget (590 of 590 KiB): the next weight on it needs room made first.

## The nineteenth review's fixes (#2702)

The nineteenth review (of #2680-#2697) found `Store::meet` correct, and these around it:

- A change over 1,000 files was cut without a word, on its page and in the text diff review apps
  read. The change page says how many more there are, and the text diff ends with a line saying it
  (and `X-Roll-Files-Total`).
- Compare gave up past 5,000 of head's own changesets (reviews' limit), so a release branch against
  a main far ahead read as too far apart, its cherry-picks as removals: only the walk's total bounds
  a compare now. Reviews, the push scan and the secrets check skip the walk when one side is on the
  other's first-parent line (the skip pointers say so at once).
- A compare past the walk said its changeset list was whole when it wasn't.
- Renames pair as git does: the same kind of file only (a symlink never pairs with a file), the same
  name first when several deleted files hold those bytes; the text diff has git's `similarity index`
  and mode lines; `roll code` prints an R. Blame looks for a move only in a changeset of at most
  1,000 files.
- End or Home on a long file scroll to the line as they focus it; the window forgets heights it
  measured with wrap or the blame gutter when those change; blame follows the address on Back.

## A long file has a find of its own (#2705)

A file windowed past 2,000 lines hid what wasn't drawn from the browser's find.

- ⌘F on such a file opens the diff's find (`FindBar`, `findInText` over the file's text): every
  match counted, rows not drawn included; stepping draws the match's block and brings it to the
  middle; matches are painted with the CSS Custom Highlight API, so no row draws again for them.
  Shorter files keep the browser's own find.

## Merge bases remembered; "Changes since" by version (#2708)

- Where two changesets' histories meet is remembered (4,096 answers, keyed by the repo and the
  two ids, which never change): review status, the push scan and the secrets check asked again on
  every read of a change, walking each time.
- A release's "Changes since" is the previous version where the tags are versions (`v1.2.4` cut
  after `v2.0.0` is since `v1.2.3`; a release candidate before its release), else the release made
  before, as it was.

## Where a name is defined and used (#2711)

The index had every repo's definitions and references (roll's reviewer reads them) and nothing
showed them: following a function to where it's defined, or seeing who calls it, meant code search.

- `GET …/symbols/{name}` answers where a name is defined (path, line, kind) and the files that use
  it (most uses first, with their first lines), from the default branch's index; MCP's
  `find_symbol` is the same, for agents.
- ⌘/Ctrl-click a name in a file: a small panel by the click lists both, each a link to its line.
  The `?` sheet says so.

## A file says who owns it (#2716)

- `GET …/codeowners/{*path}` answers who CODEOWNERS (at the default branch's head) says owns a path:
  its last matching rule, as review rules read it; MCP's `file_owners` is the same, for agents
  choosing reviewers.
- A file's toolbar line says "Owned by @acme/core, agent:fixer" (GitHub's "Owned by"), the rule and
  its line in the hover.

## The twentieth review's fixes (#2719)

The twentieth review (of #2699-#2711) found, and this fixes:

- "Changes since" was guessed in the browser: a release past the newest 100 linked a newer one,
  the list chose within its page of 10, and version tags misparsed (`web@2.0.0` against
  `api@1.9.9`, `rc.10` before `rc.9`). The API now answers each release's `previous` as its notes
  take it (the nearest published release in its tag's first-parent history), and the guess is gone.
- A common name's lookup sorted every row for it under the repo index's one connection: an index on
  `(name, count, file)` lets the limit stop the read. A symbol answer's head is the index's own,
  read with its places.
- The symbol panel says it answers for the default branch and why a short or common name isn't
  found; it opens only on code, gives the keyboard back, closes on scroll, fits a phone, and its
  Escape no longer clears the line selection.
- ⌘F takes only the platform's find key (not ⌘⇧F, not a Mac's Ctrl-F in a field), and a second
  ⌘F in the bar is the browser's.
- A token reader's middle click on Raw or a download saves it (the bare address needs the token).

## A name's places from the keyboard and by touch (#2720)

- `r` on a name selected in a file (a double click, or shift and the arrows) opens where it's
  defined and used, as ⌘/Ctrl-click does; the `?` sheet lists it.
- On a touch screen, a name a long press selects gets a "Where it's used" button by it.

## A compare remembers where its revisions meet (#2721)

- Where a compare's two revisions meet, how far behind head is, and head's own line to there are
  remembered by the two ids (1,024 compares): the walk can read 200,000 changesets, and a public
  compare page is read by anyone, again and again. Its files are still read each time (capped).
- The name under the pointer, or selected, is any script's letters (`naïve`, `größe`), not ASCII
  only.

## The twenty-first review's fixes (#2723)

The twenty-first review (of #2716-#2721) found, and this fixes:

- Two releases of one changeset were each other's `previous` (an empty compare, the older naming
  the newer): on its own changeset a release follows only one published before it. Past 200
  releases `previous` was null (the tag map stopped there): every tag's changeset now comes from one
  read of the refs, not a lookup a release.
- `file_owners` answered a folder by its file rules (`src` as `*`'s): it's a file's lookup, said so,
  and `.`/`..` parts are refused.
- #2721 picked names in any script the index never stores (it reads ASCII names): back to ASCII,
  and the index's own reading is in Next.
- A change of over 5,000 commits on main's line read as known, then too far apart once anything else
  landed: the first-parent shortcut counts its own changesets against the same limit.
- A symbol lookup reads the index's head and its answers under one hold; a CODEOWNERS or
  review.yaml read that failed isn't remembered as absent for the head.
- The touch button hides when the page scrolls, draws again only when the pick changes, and shows
  on touch laptops too; ⌘F works on non-Latin layouts (`KeyF`); the find says "not highlighted"
  where the browser can't paint matches.

## Owners are links; a release's previous is remembered (#2724)

- "Owned by" links each owner (`@name` to its page, `@org/team` to the org's, `agent:x` to the bot's)
  and says "(on main)" in words when the file is read at another revision (CODEOWNERS is the
  default branch's).
- A release's `previous` is remembered by its tag, its changeset and a fingerprint of every
  published release's tag and changeset, so a page of old releases walks back once, not on every
  read, and a publish, a deletion or a moved tag reads again.

## A line's names from the keyboard (#2725)

- `r` on a focused line number (the numbers' one tab stop) offers the line's names: one opens where
  it's defined and used at once, several come as a small menu (the arrows and Enter), the keyboard
  going back to the number after. A selection the keyboard can't make in code text isn't needed.

## The twenty-second review's fixes (#2731)

The twenty-second review (of #2723-#2724, and a pass over repo browsing) found, and this fixes:

- A review file (`.roll/review.yaml`, CODEOWNERS) that couldn't be read let a push land without the
  owners' review, and a change could be judged by the previous head's looser rules: a failed read is
  now `rules_unread`, a blocker on every change and on direct landings (which then open a change),
  read again on the next ask.
- Every release read scanned all the repo's refs (joined and derived): a release's `previous` reads
  only the tag refs (`Store::tag_changesets`).
- A change that merged a big side branch on top of main still flipped to too far apart when main
  moved (the first-parent count missed second parents): a change on top of main is walked (its own
  changesets only), as it is once main moves.
- On an ancestor changeset, a release published later (`v1-lts` after `v2`) became the previous:
  only one published before it counts.
- `…/codeowners/src/` answered a folder as a file: a trailing slash is refused.
- ⌘F and ⌘G took Dvorak's Ctrl+U and Ctrl+I: a key's place counts only where the layout types no
  Latin letter (`lib/letter-key.ts`); an owner listed twice no longer repeats a React key.

## A changeset leads to its change (#2734)

- A changeset's page says "Landed from #12 …" and links the change it landed as (the API's
  `change` on `GET /changesets/{id}`, found by `landed_as`, now indexed).
- Its git id copies whole (a button on the short one): roll's own Copy gives the `cs_…` id.

## A diff's file leads to the file (#2737)

- Every file in a diff (a changeset, a change, a compare) has two actions beside its name: the file
  at the diff's revision (not for a deleted one) and copying its path.

## Addresses pasted from GitHub land (#2739)

- `/commit/<sha>` (a git commit id resolves to its changeset), `/pull/<n>` (and `/pull/<n>/files`),
  `/pulls`, `/issues/<n>`, `/issues`, `/blame/<rev>/<path>` and `/tags` under a repo redirect to
  roll's pages; anything else under a repo is still a 404. One catch-all route does it (`$.tsx`):
  the route tree is in every page.
- To make room for it on the repo page (at its budget), the queue's blocker copy and live strip
  summary are their own small modules (`queue-blockers.ts`, `queue-live.ts`): a repo page loaded the
  whole queue module (9.7 KB) for them. Repo page: 587 of 590 KiB.

## A diff's file shows all its lines (#2742)

- "Show all lines" beside a file in a diff (not a deleted or binary one) reads the file at the
  diff's revision and fills every gap between hunks with its unchanged lines, numbered on both sides
  by the offset the hunks leave (`expandAll` in `lib/diff.ts`); threads keep their lines.

## A diff hides whitespace (#2745)

- "Hide whitespace" beside the diff's layout switch (remembered like it): in each run of removed
  then added lines, the pairs that are the same once whitespace is gone read as unchanged
  (`hideWhitespace` in `lib/diff.ts`, from the patch alone; a run past 500 by 500 lines is left as
  it is). A reformatting change reads as what it changed.
- "Show all lines" isn't offered on an added or deleted file, which shows every line already.

## The twenty-third review's fixes (#2746)

- Find in a diff reads the lines the files show: after "Show all lines" and with whitespace hidden
  its matches were counted on the patch alone, and landed on the wrong rows (`fileLines` in
  `lib/diff.ts`, one builder for both).
- A file's whole text is held by the diff with the revision and patch it was read for: a change's
  new revision shows its changes again, not the old text (the change pages read it at the compare's
  head, not the change's newest).
- "Show all lines" is a toggle ("Show the changes only"), keeps the focus while it reads, says when
  the file couldn't be read, opens a folded file, and isn't offered on a submodule.
- A removed line starting `--` or an added one starting `++` was dropped from the diff, and from
  its counts on the server: file headers are only what comes before the first hunk.
- A changeset's "Landed from #N": a pull request a host merged (no `landed_as`) is found by its
  head; an outsider's title is marked `outside`, so lockdown withholds it.
- More addresses from hosts land: `/commit/<sha>.patch` and `.diff`, `/pull/<n>/commits/<sha>`,
  `/commits/<rev>/<path>`, `/releases/latest`, and GitLab's under `/-/` (`merge_requests`, `blob`,
  `tree`, `commit`, …).


## A changeset's message links (#2750)

- On a changeset's page, its message's web addresses and `#123` are links (a message isn't
  Markdown: only those two; `C#1`, `a#2` and `&#3` stay text, and an address ends before the
  sentence's closing marks). `#N` leads to the pull request, which sends an issue's number on, as
  comments' references do (one pattern, `REF` in `lib/message-links.ts`).
- History's rows link a title's `#N` to its change, the rest of the title to the changeset
  (GitHub's commit list).

## A diff's gaps open twenty lines at a time (#2753)

- Each hunk row has buttons in its number columns (GitHub's): twenty more unchanged lines below the
  change above, twenty more above the change below, or the rest when twenty or fewer are left; the
  first gap opens upward only, and the one after the last change downward (it has a row once the
  file is read). The file is read once, on the first press (`expandSome` in `lib/diff.ts`: each
  hunk row's gap is known from the patch alone, the last one from the file). A gap shown whole
  loses its row; "Show all lines" still shows every gap at once.
- What's shown is held by the diff with the file's text (`Expansion`), so find in the diff reads
  the same rows.

## A README's code blocks and alerts (#2755)

- A README's (or a markdown file's) code blocks are highlighted by their fence's language, with
  shiki's classes as a file's view, in the loader, and have a copy button (shown on hover or
  focus, always on touch; `lib/readme-code.ts`). Only the blocks' text is read and written back,
  escaped again, so the API's sanitizing holds.
- GitHub's alerts (`> [!NOTE]`, TIP, IMPORTANT, WARNING, CAUTION) render as titled blocks
  (comrak's `alerts`), warnings and cautions in danger, the rest in the accent. The sanitizer keeps
  only roll's own classes (`markdown-alert*`, a code block's `language-*`): a README could set any
  class before, and so take the page's own styles.
- A repo with no README at its root shows `.github/`'s, else `docs/`'s, as GitHub does (the API's
  `readme` and `/readme/{rev}` both).

## Editing a file in the browser (#2756)

- Edit (a pencil) beside Raw on a file, and Add file on a folder and the repo's home, for whoever
  can change the repo, open `/<repo>/edit/<rev>/<path>` (GitHub's address; `?new=1`: a new file in
  that folder, its name typed, folders too). The file is read at the changeset its folder was
  listed at, which is the write's base, so a landing since merges in or comes back as a conflict,
  never overwritten. Its mode is kept (a write without one is 100644, so a script would lose its
  `x`), and a file written with `\r\n` throughout goes back so (a text box reads every break as
  `\n`). Binary, non-UTF-8 and files over 1 MB say why they can't be edited here.
- Commit directly to the branch (land: landed opens the file, a queue repo's write becomes its
  change in the queue, a conflict or blockers say so) or open a pull request with it; a tag or a
  changeset only takes a pull request. Tab indents (the file's own tab or spaces); Esc then Tab
  leaves the box. Leaving with changes asks first.
- The repo page is at its budget (590 of 590 KiB) with Add file on it.

## History filtered (#2759)

- The commits page filters by words in the message, the author's name or email (any case) and a
  range of days (UTC, both ends kept), held in its address and kept by its links (`lib/commit-filter.ts`);
  `GET …/log` takes `author`, `q`, `since` and `until`, and so does MCP's `log`.
- A page reads at most 20,000 changesets (`LOG_SCAN`). It used to end there without a word, the
  cursor dropped once a page came back short: now the cursor goes on whenever history does (the
  last changeset read, matching or not), and the page says it stopped and Older looks on. A page
  that ends with history gives no cursor (it gave one leading to an empty page when the last page
  was full).

## A file's history follows its renames (#2760)

- A file's history goes on past the changeset that added it, under the name it was renamed from
  there (`follow=1` on `GET …/log`, and MCP's `log`: the same bytes and kind deleted in that
  changeset, one of the same name first; `git log --follow`'s exact renames). Rows under the older
  name say "as old/name.rs", and their file link opens that name; the cursor carries the name the
  next page goes on with (`cursor_path`, the page's `at`).
- A path's history that read 20,000 changesets without one said "No changesets." above Older: it
  says it read that many, and Older goes on.

## The twenty-fourth review's fixes (#2761)

- Editing in the browser:
  - "Add file" with a name that's there says so: it used to replace that file (with mode 644).
  - A pull request is offered on the default branch only: a change goes there, so from another
    branch it carried that branch's whole work. On another branch the edit is committed to it; a
    tag or a changeset links to editing the file on the default branch.
  - Tab indents and Shift+Tab outdents each selected line (it replaced the selection), through
    the browser so Undo takes it back, with the file's own unit (a tab for tab-indented files,
    Makefiles and Go; else its two or four spaces; a new file two).
  - A byte order mark goes back as it came; a file mixing line endings says the save writes
    Unix's (a text box can't keep both).
  - Leaving through a link with unsaved edits asks in roll's dialog (`useBlocker`), not only on
    closing the tab; the new file's name error is the field's description.
- A filtered history page (20,000 changesets of synchronous reads) runs off the async threads.
- A README's highlighted code is kept by its HTML (checked whole on every hit, 8 M characters in
  all): the server rendered it on every visit.
- The gap after a diff's last change has its row before the file is read (twenty down), unless the
  patch shows it reached the end (an added file, a `\ No newline`).
- A gap button keeps the focus as lines come in; a README's copy says "Copied" to a screen reader.
- READMEs in GitHub's order: `.github/`'s, then the root's, then `docs/`'s.
- GitLab's `/-/commits/<rev>`, `/-/merge_requests`, `/-/branches` and `/-/releases` land;
  `/releases/latest` asks the API for it (a page of prereleases hid it).
- To fit the repo page (590 KiB), a package's kind icon and tag chip are their own module
  (`packages/chips.tsx`): the repo page loaded all of `packages/shared.tsx` for them. Repo page:
  588 of 590 KiB.

## History's rows name their branches and tags (#2762)

- A row in a history names the branches and tags at its changeset (GitHub's commit list labels):
  branches first, three, then how many more, each a link to its own history. The page reads the
  refs beside its log (`refMarks` in `lib/repo-read.ts`); a ref under `refs/` that isn't a tag
  isn't marked.

## Deleting, uploading, and an edit's preview (#2765)

- Delete (beside Edit on a file) and Upload (beside Add file on a folder) open the editor's page in
  those modes (`?delete=1`, `?upload=1`): a delete says what goes and commits `delete: true`; an
  upload takes picked or dropped files (25 MB each, 40 MB in all, inside the API's limits in
  base64), says which replace a file there (keeping its mode), and lands to the folder. The same
  commit section as an edit: straight to the branch, or a pull request on the default branch.
- An edit's "Preview changes" shows its diff against the file as read, in the diff view
  (`toPatch` in `lib/diff.ts` makes `diffLines`' rows a patch with three lines of context).

## The twenty-fifth review's fixes (#2766)

- Shift+Tab with the caret in a line's indent selected the whole file (the selection's end went
  before its start), so the next key replaced it: the caret stays a caret on its line. A tab unit
  outdents spaces by up to four.
- A followed file's history two pages past a rename went back to the new name (the API leaves out
  `cursor_path` when it hasn't changed): the older name carries on.
- "Preview changes" compares only what's between the lines both versions share (a one-line edit
  of a 2,500-line file showed as every line replaced: the LCS gives up past 2,000 by 2,000), and
  without the final newline (a phantom last line; adding or taking it away is said instead). The
  text box stays while the preview shows, so its undo, caret and scroll do too.
- The gap row after the last change was an empty bar wherever nothing can be expanded (a
  preview, a submodule): it's marked only where a file can be read (`canExpand`), find too.
- The README highlight cache counted a concurrent render's entry twice, and emptied itself.
- The edit page's address keeps its own key (`?new=1`, not a `mode` the router would add), and
  another file or mode is another editor (nothing typed for one goes to the other).
- Uploads: a dropped folder is named and left out; a name a folder or link here has is refused.
- A history page reads only the refs at its changesets (`GET …/refs?at=`, MCP's `list_refs` too):
  every tag came with every page. A followed rename in a changeset deleting over 2,000 files looks
  among the same name only.

## Code search shows each match's surroundings (#2770)

- `GET …/search?context=1-3` (and MCP's `search_code`) keeps the lines before and after each match
  (`before`, `after`; code-index's matcher, at a revision too). The search page asks for two and
  shows each file's matches in runs with their surroundings, those that touch joined and a `⋯`
  between the rest, the matched lines brighter (`lib/search-context.ts`).

## Every branch and tag downloads (#2771)

- Branches and Tags give each row a ZIP link (GitHub's per-ref Download ZIP: its files without
  git, `…/archive/<ref>.zip`, by its full name so a tag and a branch of one name differ; a token
  reader's private download through `DownloadLink`). The header's Clone menu keeps the default
  branch's.

## A CSV or TSV file is a table (#2772)

- A `.csv` or `.tsv` file opens as a table (GitHub's): its first row the header, each row
  numbered, quoted fields as RFC 4180 has them (commas, line breaks, doubled quotes), a cell's
  long text on hover; Preview and Code switch as a Markdown file's do. Parsed in the loader and
  bounded (1,000 rows, 50 columns, 500 characters a cell; said when cut), so only what shows leaves
  it (`lib/csv.ts`).

## The twenty-sixth review's fixes (#2774)

- SECURITY: MCP's lockdown withheld a fork's search match (`text`) but not the lines around it
  that `context` added (`before`, `after`): six lines of a fork's own words a match reached a
  model. They're its author's text now (roll-auth's lockdown fields; a blame range's `before`, a
  changeset id, is withheld on an outside record with them).
- A CSV with a quote that never closes was one cell of the rest of the file (cut, unsaid): it's
  read as text. Columns cut at exactly the 1,000th row say so; blank lines aren't rows.
- A link to a line of a CSV (a search hit, a permalink, `#L12`) opens its Code view, where lines
  are; the table's scroller takes the keyboard and has a name.
- Shift+Tab with a selection ending in its last line's indent kept the selection (it collapsed);
  a file starting with a newline indents from its first line.
- A tag's ZIP on Tags is named for the tag (`repo-v1.zip`, as its release's), unless a branch has
  its name. A search match's context lines aren't links (one stop a match). An upload's folder
  note clears when files are picked.

## An SVG's source, and where a submodule lives (#2777)

- An SVG shows as a picture with Preview and Code beside it (its source highlighted as XML,
  `?plain=1`), as a Markdown file's.
- A submodule's row names the commit it pins (`lib @ abc1234`) and links to where it lives at that
  commit, as GitHub's does: the tree API reads the root's `.gitmodules` (only when the folder has
  a submodule) and gives each one `submodule: {commit, url}`, its address turned into a web page's
  (`https://host/path` from an https, ssh or `git@host:` address; nothing for a relative or other
  one, `render::web_url`).

## A folder holding only a folder folds (#2779)

- A folder whose only entry is a folder (and so on) reads as one row, `src/main/java`, opening at
  the end of the run (GitHub's): the tree API gives it `fold` (the path past it), looked up for a
  folder's first 50 folders, 8 deep.

## A branch names its pull request; tags by version (#2781)

- A branch's row on Branches links its open pull request (`#12`, its title on hover; the newest
  200 open changes are read beside the refs), as a pushed branch opens one.
- Tags are newest version first (`v1.10` before `v1.9`, a numeric collation): they were by their
  latest change's time, read for the first 60 refs only, so the rest came in no order.

## The twenty-seventh review's fixes, and 15 KiB off the repo page (#2782)

- SECURITY: MCP's lockdown didn't withhold a fork's tree entries' new `fold` path or `submodule`
  address (names and a URL the fork chose), and a fork's root listing (`/tree/{rev}/`, what
  `list_tree` without a path reads) was never marked outside at all: both are now.
- Folding read up to 400 listings (each with every file's size) on the async threads, on every
  tree read: it's asked for (`?fold=1`, the file table only), off them, and follows tree objects
  alone (`Store::fold_chain`).
- A link to a CSV's line went to the site's root (a bare `?plain=1` resolves there): it keeps the
  file's path.
- Tags: a release before its pre-releases (`v1.0.0` above `v1.0.0-rc10`), names that aren't
  versions after the versions (`lib/versions.ts`); the latest changesets read are every branch's
  and the newest tags', the ones shown first.
- A submodule's https address keeps its port; `.gitmodules` keys are any case and a value ends at
  a comment.
- 28 files took only the loading lines (`Connecting`) from `components/ui`, which loads all of it
  (icons, the dot field, the clipboard): they take them from `components/loading`, and a
  convention keeps it. Repo page: 575 of 590 KiB.

## Lockdown's sweep (#2786)

- Three reviews in a row found a new field carrying a fork's words past MCP's lockdown (search
  context, a tree's `fold`, a submodule's address). A test now plants one word in every name,
  content and message a fork chooses and calls every read tool at its revision under lockdown
  (files, trees, history, its changeset, a compare, search with context, blame): the word in any
  answer fails it, whatever the field is called. Checked against a mutant: without `before` and
  `after` withheld, it fails at search.

## The twenty-seventh review's rest (#2791)

- The sidebar's tree folds as the file table does (`src/main/java`, opening at the run's end, and
  opening and closing by its own path).
- A link to a line of a rendered Markdown file or an SVG picture opens its Code view, as a CSV's
  does (one check in `FileView` for every preview).
- A relative submodule address (`../lib`, git's: relative to the repo's own) names the roll repo
  beside it (`render::relative_url`; one that climbs out, or isn't `owner/repo`, none).

## A pull request's page, against GitHub's (#2793)

- A review against GitHub's and GitLab's pull request pages; its bugs:
  - `j`, `k` and `v` took the file at the top as the last within 96 px, where a jump leaves it at
    128 (its scroll margin): a second `j` went to the same file and `v` marked the one before.
    They read each file's own margin now.
  - A notification about a comment on a line (`#<comment id>`) opened the page and nothing more:
    its thread is focused now (its file open, the card scrolled to; `#thread-<id>` too).
  - A comment being written on a line, or a reply, was lost when its row was drawn again
    (context expanded, whitespace hidden, the layout switched, a range extended): the tab keeps
    it (`useDraft`) until it's added, posted or cancelled. (`useDraft` kept a value only at the next
    render, which a form emptied as it closes never has: a value is kept at once now.)
  - Close was one click with no way back, and it, Land, Add to queue and a preview's Create and
    Delete showed to readers the API refuses: they're a writer's, and Close asks first.
  - "Landed as" on the signed-in page links its changeset, as the public one does.

## Since your review (#2794)

- When a person's latest review of a pull request read an older head, its diff offers "Since your
  review (rev N)" beside "All changes" (GitHub's "changes since your last review"): what differs
  between the head they reviewed and the head now, tree to tree (`compare/{reviewed}..{head}`), with
  its threads and Viewed marks as the whole diff has them.

## Behind the default branch, before landing (#2797)

- An open pull request whose base the default branch has moved past says so before anyone tries
  to land it (GitHub's "out-of-date"): how many newer changesets, and the files both changed,
  where landing may conflict (roll merges each file three ways: lines apart still merge), or that
  none are its files. It reads the default branch's side since they parted
  (`compare/{head}...{default}`), so a conflict isn't found only by landing.

## The rail stays; links to a file (#2800)

- A pull request's rail (what decides whether it lands: blockers, checks, the review) stays in view
  all the way down a long diff, under the page's header, scrolling on its own when taller than the
  window; the public page's too.
- A file's header copies a link to it in the diff (`#diff-<path>`), and the page opens at the file
  a link names once the diff is drawn (it comes after the page, so the browser's own jump missed).

## The twenty-eighth review's fixes (#2802)

- The behind note (#2797) never showed: it asked the pull request's own compare how far behind it
  was, and its base is where it left the default branch, so never behind (its test mocked an
  answer the server can't give). It counts the default branch's side now.
- The page read the repo again every 2.5 s and every effect keyed on that object ran again: the
  whole diff was fetched anew (1,000 files of patches a poll, a tab), "Since your review" fell back
  to loading and redrew, and a `#diff-` link snapped the page back to its file. Effects key on the
  repo's name and the reviewed head; a link to a file or a comment acts once.
- "Since your review" has its own Viewed marks (a file's patch there isn't the whole diff's) and
  only its files' new-side threads; its error stays in it; it goes back to all changes when there's
  nothing newer than the reviewed head.
- `j` and `k` stay on the file they went to while its header is in the top half (a short file at
  the page's end never reaches the top). A line comment's draft is the selection's side and first
  line's; a reply's box closes with its row (Resolve shows again), keeping what it says.
- The AI review menu is placed against the window (the rail scrolls on its own and clipped it), as
  a `pop`. The `#L` redirect keeps the address's other query.

## A search past its first hundred (#2803)

- A code search cut at its first 100 matches offers the rest up to the API's 500 ("show up to
  500", `?more=1`, the query kept); past that, narrowing the path is still the way.


## A file's name stays in view (#2804)

- A file's header in a diff (its name, counts and actions) sticks under the page's header while its
  lines scroll, as GitHub's does, on every diff: the file's box clips its corners with
  `overflow-clip`, not `hidden` (which made it a scroller the header stuck inside, so never).

## A link to a line of a diff (#2805)

- A line number in a diff is a link to its line (`#diff-<path>:R12`, `L` for the old side), and
  shift-click makes a range (`:R12-R18`), as on GitHub: the address names it without moving the
  page, and the rows stay highlighted. On a pull request's page the click also starts a comment, as
  it did. A link followed opens its file (a folded or Viewed one too), draws the rows and puts them
  in the middle of the screen; a line outside the diff opens at the file (`lib/diff-link.ts`).

## A pull request's revisions (#2809)

- Beside All changes and Since your review, a Revisions menu lists each push, newest first: one
  shows what that push changed (from the head before it), shift-click another for the range
  between them, as GitHub's commits menu and GitLab's versions. Files and trees are compared tree
  to tree, and when the base moved between them (a rebase, a merged default branch) the page says
  the diff holds that too. Threads and the composer are there only on a view that ends at the head.
- `GET /v1/code/changes/{id}/revisions` (each revision's base, head and time, newest first, 100 a
  page): the change's revisions were stored but never served.
- The page everyone reads has the menu too, and lost 174 KiB: asking for a review (its reviewer
  picker, which brought base-ui's combobox and floating-ui) is `request-review.tsx`, loaded only
  with the page a writer works on. Its budget goes from 1,120 KiB to 990 (946 now).

## A pull request's timeline (#2816)

- The conversation interleaves, by time, each push after the first ("Revision 3 pushed", its
  changes a click away: the revision picked and the diff brought up), each review (who, what verdict,
  on which revision, a link to its card) and how it ended (landed as, closed), as GitHub's timeline
  does (`lib/change-timeline.ts`, `components/code/timeline.tsx`; the conversation takes `events`).
  Labels, draft and the queue keep only their latest state, so they aren't in it yet.

## The twenty-ninth review's fixes (#2818)

- A part of the diff that ends at the head (a revision picked, Since your review) takes comments on
  its new side only (`compose.newSideOnly`): the server anchors an old-side comment at the merge
  base, which isn't that part's old side.
- Line links: a followed link opens only the file it names (`reveal` carries its path), so a click
  in another file afterwards marks without a jump; the link a page followed or made is followed
  once per page (`followed`, module-wide), so picking a revision (another viewer) doesn't re-follow
  it; the same address again isn't written (the router would reload the route); a range whose first
  line is outside the diff opens at the first it shows; the row is looked for inside its file; line
  numbers aren't tab stops. Line links are opt-in (`lineLinks`, the code pages): the agents
  session's diff doesn't rewrite its address or scroll its canvas.
- The sticky file header takes `--diff-top` (0 in the agents session's own scroller) and is square,
  so stuck mid-file its corners don't show lines.
- Revisions: another pull request starts on all its changes (the pick and the list reset); a part
  cut at the files a compare holds says so (`Truncated`); past a hundred, "Load older revisions"
  reads the next page; a range from revision 1 is the last revision on its own base; Since your
  review says when the base moved; a part shows nothing of the last pick while the next is read.
- The menu: items are checkboxes (a range checks several) in `role="none"` list items, Enter gives
  the keyboard back to the button, Tab closes it.
- The revisions route is in the auth matrix test.

## Each revision's message; the pick in the address (#2823)

- The revisions menu and the timeline's pushes show each revision's head message, as GitHub's
  commits list does: the revisions route answers `summary` (its head's first line, read off the
  async threads) and `outside` (a fork's pull request: MCP's lockdown withholds `summary`).
- The revisions picked are in the address (`?revisions=2-3`, `usePick`): a view to share, kept on
  reload; another pull request starts where its own address says.

## A rebase marked; Viewed on a picked revision (#2825)

- A revision on another base than the one before it reads "rebased" in the revisions menu and
  "pushed, rebased" in the timeline: its diff holds what the default branch changed, said before
  it's picked.
- A picked revision's files can be marked Viewed, one set for every part of the diff (Since your
  review's): a file viewed on one revision reads "changed since you viewed" on another.

## A link to a folded line; a range by touch (#2826)

- A link to an unchanged line the diff folds away shows every line of the file first (once per
  link, as Show all lines does), then opens at the line; a file that can't be read, or a line that
  isn't in it, opens at the file.
- The revisions menu has a Range toggle: each click extends the pick and the menu stays open, a
  range without Shift (a touch screen).
- Decided: a line link names the line in the diff the page shows, not a revision (GitHub's pull
  request links aren't pinned either); pinning one (GitLab's `diff_id`) would put a revision in
  every line link's address for the rare link read after a push. A view of a revision has its own
  address (`?revisions=`), and a line link copied there opens on it.

## Blame says what each change was (#2828)

- A blame run's second line has its changeset's message (its first line), as GitHub's blame does,
  each `#N` in it a link to that pull request or issue and the rest to the changeset
  (`MessageTitle`); a one-line run keeps it in the changeset's tooltip.

## Videos and sounds play (#2831)

- A video (mp4, m4v, webm, mov) or a sound (mp3, m4a, ogg, wav, flac) in a repo plays on its file
  page, as on GitHub: streamed from the API's own address (it's never read whole to be shown), which
  serves them inert (`render::content_type` names the sound types now; `nosniff`, the sandboxing
  CSP); where the browser can't load that (a repo only its readers see) it's read as the viewer
  and played from memory up to 64 MB, else the page says to download it. The dashboard's policy
  gains `media-src 'self' blob: <API>` (none before: no media played anywhere).
- PDFs stay a download: the API serves them as attachments (a PDF opens as a document that can hold
  scripts and links), and showing one inside the dashboard would run a PDF viewer on its origin.

## Notebooks read as notebooks (#2832)

- A Jupyter notebook (`.ipynb`, nbformat 4) reads as one on its file page, as on GitHub: text cells
  as markdown (raw HTML stays text, `#N` linked), code cells highlighted in the kernel's language
  with their count, and under them what they printed, their pictures and their errors (colour codes
  taken out); Preview / Code as Markdown's (`?plain=1`). Nothing in it runs: an output's HTML is left
  out for its plain text, a picture is a `data:` image only when it's base64 (`lib/notebook.ts`),
  and code is highlighted only while a file's worth is read.

## A branch with a slash in a pasted address (#2835)

- An address from GitHub puts a branch's slashes in the path (`/tree/feature/login/src`,
  `/blob/…`, `/commits/feature/login`), which read its first segment as the branch: when that finds
  nothing, the page tries the branch a segment longer each time (at most four, `lib/slash-rev.ts`)
  and goes to the first that's there, at roll's own address (`feature%2Flogin`), its query kept. An
  address that finds nothing either way is still a 404, and a page that reads costs nothing more.

## The editor numbers its lines and renames (#2836)

- The browser's editor has line numbers beside the text (one text node, moved with its scroll, as
  wide as the last number), and the file's name is a field: a new name renames it, written at the
  new name and taken from the old in one commit ("Rename a to b" when the message is left empty),
  never over a file that's there.

## The thirtieth review's fixes (#2839)

- Raw files answer byte ranges (206 with `Content-Range`, 416 past the end, `If-Range`;
  `Accept-Ranges: bytes`): a video seeks, and Safari's player (which asks for nothing else) plays;
  the video plays inline on iOS. A public repo's recording that won't play isn't read into memory
  (its address loads for anyone: it's the format), and a late read for another file is dropped.
- A change keeps when it ended (`ended_at`, set once as it lands or closes, cleared on reopening):
  the timeline's "Landed" and "Closed" no longer move with later edits, previews or a mirror's
  webhooks.
- A shared `?revisions=2#diff-…:R10` opens that revision at that line (a followed link is keyed with
  the address's query, and the whole diff shown before the pick applies doesn't follow it); picking
  another view drops a line link from the address (it was the old view's). A pick the revisions
  can't show is cleared; "Show its changes" is offered only where it can; "Load older" twice adds a
  page once; the Range toggle is one opening's and shows a check; Viewed marks are a view's own.
- A pasted slash-branch address costs one cheap probe (does the revision exist?) and four more only
  when it doesn't, instead of up to three full reads per 404, and GitLab's `/-/commits/…` too.
- Notebooks: prose's `#2` isn't a pull request; printed text loses colour codes and keeps a progress
  line as it was left; cells past 2,000 are said to be; pictures sit on the checkerboard.
- Blame's message row links only its `#N` and addresses (the run's first line has the changeset).
- A link to a folded line reads the file only when it's 1 MB or less; else the page opens at it.

## A link to another revision shows it; the timeline's times (#2841)

- The revisions picked follow the address as it moves (`usePick` reads it again when the router's
  query changes): a link to `?revisions=2-3` of the pull request you're on, or Back, shows that view.
- The timeline's times are `<time>`s with the date and hour on hover, and its events read even
  where the conversation keeps no comments.

## A closed pull request reopens (#2843)

- A writer reopens a closed pull request from its page (GitHub's Reopen): open again at its head,
  its revisions, threads and reviews as they were, no longer ended. `POST /v1/code/changes/{id}/reopen`
  refuses one that isn't closed (a landed one stays landed) and one whose branch has another open
  pull request (it has the branch's pushes now). Closing says it can be reopened; MCP's close tool too.
- Decided: a raw file's range is cut from the whole file, as read and cached: blobs are stored as one
  compressed object each, so a range read would read it all anyway.

## Who pushed each revision (#2851)

- A revision keeps who pushed it (`change_revisions.pushed_by`, the pusher's credit: a git push's
  person, or the API caller's), and the revisions route names them (`by: {name, agent}`): the
  timeline reads "ada pushed revision 3" ("ada's agent" for her agent), and the revisions menu names
  them beside each message. The first revision is the author's (the pull request's), and the
  server's own pushes (a mirror's, applied suggestions as the server) name nobody.

## Who ended a pull request (#2853)

- A change keeps who closed or landed it by hand (`ended_by`, the person's owner id beside
  `ended_at`; none for an agent, the queue or the server), read as their name now: the timeline
  reads "ada closed this" and "ada landed it as cs_…".

## The thirty-first review's fixes (#2856)

- Reopening (#2843) is checked in the write that does it (still closed, no other open change for its
  branch: a push between can't leave two), refuses a host's pull request (the next sync would close
  it again: reopen it on the host; the button doesn't show there), a branch that's gone or has moved
  on since it closed (it'd reopen at a head the branch no longer has), and a bot's or an agent's
  token (`403 person_reopen`: a closed pull request may be one a person turned down). Closing a
  closed change returns it as it is (who closed it, and when, stay). MCP's docs and the queue's
  blocker no longer say a pull request can't be reopened, or that revising reopens one.
- A shared `?revisions=N#diff-…` isn't followed by the whole diff while the revisions are read; a
  pick older than the first hundred reads older ones before it's dropped.
- The editor's rename writes, checks and goes to its target by name (an all-digit name sorted
  first), and refuses a name a folder has.
- The timeline's hover times say UTC.

## A diff comment is edited and deleted (#2863)

- A comment on a diff's lines is edited by its author and deleted by its author or the repo's
  admins (GitHub's), as a conversation's comments are: `PATCH`/`DELETE
  /v1/code/threads/{id}/comments/{cid}`, roll's own comments only (a host's, or one roll mirrored to
  a host, is changed there: 409). A thread's last comment deleted resolves it (an empty thread would
  hold a "resolve conversations" rule) and a change's threads leave it out. On the page: a pencil
  and a bin beside the comment, the edit in place (⌘↵ saves, Esc leaves), "· edited" after.

## Reactions on a diff's comments (#2866)

- A comment on a pull request's lines takes reactions as its conversation's comments do (GitHub's):
  the change's `…/comments/{cid}/reactions/{emoji}` takes its threads' comments too, and its
  reactions list holds theirs with the rest; on the page each thread comment has the reaction bar.

## A pull request's issue by number (#2872)

- A pull request's linked issue reads as GitHub's does: `#12` and its title, a link to it, done or
  open by its mark (`LinkedIssue`, read by its id), on both pages; its id until it's read.

## Load diff (#2874)

- A file the server doesn't diff by default ("Diff too large to show") has GitHub's "Load diff": both
  sides read as the viewer (their sizes asked first: over 4 MB, the file's own page is the way), and
  diffed here (`diffLines`, its common start and end trimmed), shown as any other file's diff, its
  gaps, find and Viewed with it. The pages hand the viewer the old side's revision (`DiffAt.base`: a
  pull request's merge base, a changeset's parent, a compare's base).

## The thirty-second review's fixes (#2875)

- SECURITY: changing a comment on a diff's lines (#2863) took its owner from the caller's
  `X-Roll-Agent` header, which names an agent to post as: a reader of a public repo could rewrite
  or delete any agent's or bot's comment (and plant a suggestion under its name). Whose a comment is
  now comes from the credential alone (`Code::own_reviewer`: a bound agent's token, a bot, a person,
  an app), never a header; a test plants one with the header and is refused.
- An edit marks the comment outside when its author can't push now (MCP's lockdown withholds it). A
  delete blanks the comment's text (a pasted secret goes with it) and resolves its thread when no
  comment is left, in one write; a thread whose comments are all gone holds no "resolve
  conversations" rule (`count_unresolved` counts threads with a comment). Reactions on a deleted
  comment aren't listed.
- A comment on the host too (`mirrored`, now said) shows no pencil or bin. Applying a suggestion
  sends when it was read (`seen`): one edited since isn't applied (409).
- Load diff: a file over the server's limit that's binary says so (it was diffed as text), the
  header counts what it shows, a loaded diff is kept with the revisions it was read at, a change of
  only the last newline is said, and past 20,000 changed lines the file's own page is the way.
- An address's revisions on a pull request with one revision are dropped (its line link kept).

## A pull request's history in its timeline (#2879)

- A change keeps what happened to it besides its pushes and comments (`change_events`: labels added
  and removed, its title from and to, draft and ready, the merge queue, closing and reopening, each
  with who did it by hand), served oldest first (`GET /v1/code/changes/{id}/events`, MCP's lockdown
  told which are an outsider's). The timeline says them in turn among the comments ("grace added the
  label bug", "ada changed the title from … to …", "ada reopened this"): a pull request closed,
  reopened and closed again shows each.

## Viewed marks follow a person (#2884)

- A signed-in person's Viewed marks on a pull request's diff are kept with roll as well as in the
  browser (`viewed_files`, `GET`/`PUT`/`DELETE /v1/code/changes/{id}/viewed`, each file by its path
  and the fingerprint of its diff), so another browser or computer opens with the same files folded,
  and a file a new revision touched still reads "changed since you viewed". A browser's own marks go
  up the first time it meets roll for that pull request; after that roll's say wins, so a file
  unticked on one computer doesn't come back from another's copy. Tokens and bots keep none.

## The thirtieth review's rest (#2887)

- A pasted address's branch is found at any depth (`/tree/a/b/c/d/e/f/src`): the refs route answers
  the refs a path starts with at a slash (`GET /refs?within=`, MCP's `list_refs` too), one read in
  place of a probe per segment (four at most before), a branch before a tag of the same name.
- Blame says a one-line run's message where its author was (the author in its tooltip): there's no
  second line for it.
- A notebook reads up to 10 MB (its pictures are most of it); its source (Code) and a notebook that
  doesn't parse stay to the 2 MB a text file does.

## A notebook's text cells, and math (#2891)

- A notebook's markdown cells are rendered by roll as a README is (`GET /notebook/{rev}?path=`):
  its pictures show, attached ones (`attachment:plot.png`, checked base64 PNG, JPEG, GIF or WebP)
  and ones beside it, and so do its links and code blocks.
- Math is drawn, in notebooks and READMEs alike (`$…$`, `$$…$$`, ```` ```math ````, GitHub's
  syntax): TeX becomes MathML on the server (pulldown-latex), which the browser draws itself, so the
  page loads nothing for it. Math that defines macros, runs past 4 KB or past a document's 1,000th
  formula reads as its source (nothing bounds a macro's expansion), and the MathML passes the same
  sanitizer, its tags and attributes listed.

## Emoji shortcodes in READMEs (#2893)

- A README's (and a notebook's text cells') `:rocket:` is 🚀, GitHub's shortcodes (comrak's, on
  the `emojis` crate); an unknown one, or one in code, stays as written. Pull request and comment
  text, which the page renders itself, still print them as written (the table would weigh on every
  page).

## A file's history past a rename with edits (#2897)

- A file's history (Follow renames, `GET /log?follow=1`) goes on past a rename that changed the
  file, as `git log --follow` does: where the file was added with no file of the same bytes deleted
  beside it, the deleted files' bytes are compared (a few, the same name first, then extension,
  each 1 MB at most) and history goes on under the one sharing at least half of its lines. The
  store's page stops there for the comparison (it reads blobs) and the page goes on, four such
  renames a page at most.

## Renames with edits in diffs (#2904)

- A changeset's and a compare's (a pull request's) diff show a file renamed with edits as one
  rename, "old → new" with its patch (git's 50% similarity: the most similar pairs first, each file
  in one pair, files of 1 MB at most, 400 pairs compared at most), as GitHub's "renamed with
  changes". A comment on its old side names the old file, as the API reads it, and its drafts show
  there. The bytes are compared off the async threads (a file's history's too, since #2897).

## The thirty-third review's fixes (#2908)

- A notebook's attached picture costs its bytes each time a cell shows it, at most the notebook's
  size in all (a cell naming one a thousand times was a thousand copies); its file and a README's
  are sized before they're read; the revision is the one it resolves to (` main` is `main`, one
  rendering), notebooks have their own cache, and a rendering over 256 KB isn't kept.
- Math keeps its spaces (`\quad`, `\,`) and its tables' alignment and rules (`aligned`, `cases`,
  `array`): pulldown-latex's sizes and fixed classes pass the sanitizer, styled under `.markdown`.
- The merge queue's lines are on the timeline however it happened: queued by Land on a queue repo
  or a revert, taken out by the queue (with why), by draft or by closing.
- A Viewed mark that didn't reach roll (a failed send, a click before roll answered) stays and is
  sent again; a repo's deletion takes its Viewed marks; a timeline reads every page of events.
- A followed history reads 20,000 changesets a page in all, renames with edits or not; a one-line
  blame run's message names its author on hover.

## A file tree beside a pull request's diff (#2910)

- On a wide screen a diff of more than two files has its files as a tree beside it (GitHub's),
  sticky as it scrolls: folders fold (a run of lone folders is one row), a filter narrows it, each
  file says how it changed, whether it's viewed (or changed since) and its open threads, the file in
  view is marked, and a click goes to it. Files opens and closes it, remembered in the browser; a
  phone keeps the list.

## Mentions in review threads (#2913)

- A review thread's reply, a line comment, a draft's edit and the review's summary offer people as
  `@` is typed, as the conversation's box does (its list, its keys), people only: a review
  thread's mention tells the person (their inbox) and summons no bot. The pull request's page gives
  the box (`ReviewTextBox`); the diff's other pages keep a plain textarea, loading nothing more.

## Comments on a whole file (#2915)

- A file in a pull request's diff has Comment on this file in its header (GitHub's file comment):
  its threads, drafts and composer sit under the header, not at a line. The API takes `subject:
  "file"` (kept as line 0), on a binary file too; it follows the file to new revisions, mirrors to
  and from GitHub as a file comment, and its suggestions don't apply. MCP's comment tool takes it.

## A pending review's comments follow a new revision (#2918)

- Comments written on an older revision of a pull request move to where their lines are now, as
  its threads do (`lib/draft-carry.ts`, the server's `lines::carry` in the browser: every line
  unchanged and still together), once the files at both heads are read. One whose lines changed is
  kept, marked outdated in the review's list to copy, and never sent (it would land on the wrong
  lines); a comment on the whole file follows the file; the old side's stay (the merge base).

## Search in commits, pull requests and issues (#2919)

- A repo's search has Code, Commits, Pull requests and Issues under its box (GitHub's scopes): the
  same words in the default branch's commit messages and in every pull request's and issue's title,
  whatever its state, each its list's own search.

## The editor highlights the text (#2920)

- The browser's file editor colours its text as the file page does (shiki, loaded when first
  needed): the colours are drawn behind the textarea, moved with its scroll, a moment after the
  typing stops, and always of the text as it is (a line its colours aren't of yet is drawn plain).
  A file over 200 KB, or of a language roll doesn't know, stays plain text.

## The thirty-fourth review's fixes (#2921)

- A comment on a whole file never panics Azure DevOps' delivery (line 0 is refused there and said
  in the conversation, as on GitLab, Bitbucket and Gitea, naming the file); a roll review's file
  comments go to GitHub after the review, one by one (a review takes line comments), each keyed to
  its own; a file comment is checked by its entry, never read; a carried one is announced; `@roll
  fix` in one describes a fix and suggests none, and Apply isn't offered; Comment on this file then
  shift-click starts a range at that line.
- A pending review's comments are carried from the revision each was written on (one written after
  a new push isn't moved again), its old side between the revisions' bases, a revision past the
  first page read from the next; a file is sized before it's read (none over 2 MB), a read that
  fails marks nothing; the carrying matches the lines where they stand together (no cap on a long
  file's distance).
- A review's summary and the names an edit adds tell the people they mention.
- The editor's colours follow a line wherever it moved, and colour a CRLF file.

## A submodule links its commit as its host does (#2924)

- A submodule's link goes to its pinned commit in its host's own form (the tree API's
  `submodule.at`): GitHub's and roll's `/tree/<sha>`, GitLab's `/-/tree/<sha>`, Bitbucket's
  `/src/<sha>/`, Gitea's and Forgejo's `/src/commit/<sha>`, Azure DevOps' `?version=GC<sha>`; a
  host roll can't tell links the repo itself rather than a guess.

## release-since.ts goes (#2927)

- `apps/dashboard/src/lib/release-since.ts` and its test are deleted: unused since #2719 (a
  release's `previous` comes from the API), kept until the land check allowed deleting a file
  #2708 added.

## Update branch (#2932)

- A pull request behind its default branch has Update branch (GitHub's) for its writers: the
  default branch merged in as its next revision (`POST /changes/{id}/update`), a merge changeset
  with main's head as its second parent, so the merge base moves (`Store::merge_edits`: what main
  changed since, taken, or merged 3-way as the lander merges), and a pushed branch moves to it
  (from the head the change has: a push meanwhile wins), so `git pull` brings it. A conflict changes
  nothing and names its files; a host's pull request updates on the host; an agent merges on its
  machine (403 `person_update`).

## Update branch rebases (#2934)

- Update branch replays the pull request's own commits onto the default branch (GitHub's "Update
  with rebase"; `Store::rebase_onto`, the lander's per-file merge), instead of a merge commit: the
  lander can't rebase a merge, so a merged-in change landed only while main stood still (on a busy
  repo, or second in a queue batch, it was refused or ejected). Its branch moves non-fast-forward,
  as GitHub's rebase does (pull with `--rebase`), as a `push` event. A branch of a repo a host keeps
  updates on the host; a change already on main is a 409; the revision is made before the branch
  moves (a crash between heals on its next push); only what it can't replay here is a 422.

## Auto-land (#2938)

- On a repo that lands directly, a writer turns on auto-land (GitHub's auto-merge; `PUT/DELETE
  /changes/{id}/auto-land`, `auto_land.rs`): the pull request lands as their landing as soon as
  nothing holds it (Land's blockers, none bypassed) and its checks have passed (all finished, none
  failed, the required ones satisfied). It's tried whenever the change is told (a check, a review,
  a push) on the repo's owner, and when the repo resumes there; a conflict turns it off, said on the
  timeline, as are turning it on and off. A queue repo's Land waits for its checks already; a
  host's pull request auto-merges on the host; an agent can't turn it on (`person_auto_land`).

## The thirty-fifth review's fixes: auto-land and Update branch (#2942)

- Auto-land waits for every check it must have, reported at its head (the repo's required and each
  `roll.toml` declares): a revision starts with none, so it no longer landed untested code right
  after a push or an Update. A finished check tells it (it waited for an unrelated event before),
  and a tell during an attempt runs another after it.
- It lands only the head it checked, claimed in one write while open with auto-land on (a push, a
  close or Turn off meanwhile wins); closing turns it off; an attempt cut short by a node going away
  is open again when the repo resumes; every blocker holds it, an outsider's change's too.
- Turning it on is `deploy` for a scoped token, as Land is (a write-only token landed through it);
  it lands only while its person may write the repo then (it goes off, said, when they can't).
- Update branch revises only from the head it rebased (a push meanwhile is a 409, never dropped).

## Auto-land tells its person; the rebase's leftovers (#2947)

- Whoever turned auto-land on hears in their inbox (`auto_land`) when it lands their pull request
  or goes off by itself (a conflict, their access, someone else closing it): "Auto-land landed it",
  or "Auto-land turned off (its timeline says why)".
- Update branch skips a changeset main already has (nothing left of it), as git does, and says why
  it can't replay here (a merge, too long) from a typed stop rather than an error's words.

## Small browse fixes (#2949)

- A semicolon CSV (a spreadsheet's where a comma is the decimal point) reads as its columns: the
  first line's separator outside quotes decides.
- Editing an empty file previews its first lines as added, with no blank line removed.
- The editor's Edit / Preview changes switch is a radio group's: one tab stop, the arrows move.

## The editor's previews (#2951)

- A new file has Preview changes too (its lines, all added), and a Markdown file has Preview (the
  text as it reads, GitHub's editor's): the switch is Edit, Preview changes and, for Markdown,
  Preview, a radio group's keys moving among them.
- Deleting a file with a message typed asks before the page is left (its message is what leaving
  loses).

## Refs looked up, not read whole (#2953)

- `GET /refs?at=` (a history page's marks) and `?within=` (a pasted address's branch) look the refs
  up by changeset or by name (`Store::refs_matching`, chunked `IN` lists), instead of reading
  every ref and filtering (a repo with tens of thousands of tags paid for each history page).

## Pull request list filters (#2955)

- `GET …/changes` takes `author`, `label`, `review_requested` and `draft` (any case; `@me` is the
  caller, a bot's token as its bot); `list_changes` passes them through.
- The list's search box reads GitHub's qualifiers (`author:ana label:"needs review"
  review-requested:@me is:draft`, `-is:draft`; `lib/change-query.ts`); words left search titles.
  "Review requested" and "Yours" sit beside it for someone signed in. A search naming `@me`
  loads in the browser as the viewer (the server reads public repos anonymously).

## Issue list filters (#2958)

- `GET …/work` takes `author` and `assignee` (names, any case; `@me` is the caller, `none` is
  nobody), and its `label` matches in any case; `list_work` passes them through. The change list
  shares the name checks (`name_filter`, `person_filter`).
- The issue list's box reads `author:`, `assignee:`, `no:assignee` and `label:`; a label chip
  links to its filter. The writer's board reads the same qualifiers on the issues it already has
  (`workMatches`). The parser is `lib/change-query.ts`, both lists'.

## Pictures in comments (#2960)

- `POST /repos/{owner}/{repo}/attachments` takes a picture from anyone who may comment (signed in,
  reads the repo): PNG, JPEG, GIF or WebP by its bytes (never SVG), 10 MiB each, 200 MiB a person a
  day, 2 GiB a repo, one object each under the repo's prefix, gone with the repo. `GET …/{id}` serves
  it to the repo's readers as only an image (nosniff, a sandbox CSP, cached privately).
- The conversation's box takes pictures pasted, dropped or picked (its picture button), holding
  GitHub's "Uploading…" line at the caret until the markdown takes its place; sending waits. The
  pull request's review boxes take them pasted or dropped.
- Comments show `![alt](url)` as a picture only when it's one of roll's own; any other image stays
  a link (a comment never makes its readers' browsers ask another server). A private repo's picture
  is read again with the viewer's credentials when the browser can't load it.

## The thirty-seventh review's fixes: list filters and pictures (#2966)

- A renamed or moved repo's pictures answer 301 to their new address (the repo's own 301 dropped
  the path, so every posted picture broke). A picture is taken down by whoever uploaded it or a
  writer (`DELETE …/attachments/{id}`). The bytes go up before the row is written; a bot's uploads
  count against its own quota (an org's bot had none), and a day allows 300 pictures too.
- `author:@me` (and any author) matches who opened a pull request, not only the author name its
  commits carry. A title search matches each word, wherever it is (`fix author:ana login`).
- Sending waits for pictures still going up in every comment box (a review reply, a draft, the
  review itself), and an upload that ends while its box is gone (a review box's Preview) still
  takes its placeholder's place when the box is back. A `$` in a file's name stays a character;
  several pictures land in the order picked.
- `-label:bug` stays words instead of meaning `label:bug`; `review_requested:` parses; a signed-out
  `@me` link shows an empty list, not an error; `[![CI](badge)](link)` is one linked picture; a
  label with a `"` stays a plain chip.

## The pull request page off its budget (#2978)

- `errorText` (one line) lives in `lib/error-text.ts`: the bots' request answer took it from
  `components/bots/app-ui.tsx`, which brought all 9 KiB of that module onto the pull request page.
  990 → 981 KiB of its 990.

## Email for the inbox (#2981)

- What writes a person's inbox row queues their mail in the same write (`mail.rs`), as their
  setting chooses: participating until they choose (mentions, review requests, assignments,
  replies, their pull requests' outcomes), all (subscriptions and releases too) or off. One mail a
  pull request, issue or release a minute; one node sends, claiming each row first, and only while
  the person still reads the repo; to their own account's address only (rolld's `AccountsMail`,
  roll-accounts' `mail_user`). Every mail has a one-click unsubscribe link (RFC 8058) signed for
  its person.
- `GET|PUT /v1/code/me/email`; the inbox's bar has an Email menu beside the filter (hidden where no
  mail goes out).

## Closing keywords (#2986)

- A pull request whose title or body says it closes, fixes or resolves an issue (`#12`, or
  `owner/repo#12`; words in code don't count) is linked to it from its write on (`closes.rs`,
  `change_closes`, in the same write as its words): the issue lists it. Landing it closes the
  issue as done; another repo's only while whoever landed it (else who opened it) writes that repo
  then.

## Squash and land (#2994)

- A pull request lands as one commit when asked (`method: "squash"` on Land, Add to queue or
  auto-land; the pull request keeps it as `land_method`): `Store::squash` makes one changeset on its
  base with its head's files at every path its commits touched, `<title> (#n)` and its description
  the message, made once a head (`change_squash`) so the queue lands what it tested; the lander
  rebases it like any change. The page has a Squash toggle beside Land ("Squash and land").

## The thirty-eighth review's fixes: closing keywords, squash, email (#3000)

- An issue lists only its own repo's changes (a private repo's change that said `fixes pub/oss#3`
  showed its title there). Another repo's issue closes only while both whoever wrote the words
  (`change_closes.by_id`) and whoever landed it write that repo; words in an HTML comment don't
  count; only the description counts (GitHub's); `préfixes` isn't `fixes`. A landing whose issues
  can't be closed still answers that it landed.
- Auto-land squashes when asked (it landed the commits as they were), and goes off saying why when
  it can't. A branch that merged main squashes (its merge base is on the merge's other side: the
  walk stops at the base's line); a squash is made again when its title or description changes;
  one that changes nothing is a 409; the other commits' authors are `Co-authored-by` trailers.
- The unsubscribe page's button works signed in (a Public rule at rolld's gate, as apps' and
  previews'). One mail that can't be read no longer holds the rest; a setting lowered since a mail
  was queued holds it back.

## Pull request assignees (#3008)

- A pull request has an assignee (GitHub's): `PATCH {assignee}` gives it to someone who reads the
  repo (or null), a writer's only and never a bot's; someone else's assignment reaches theirs as an
  `assigned` inbox row, and the timeline says `assigned`/`unassigned`. The list takes `assignee=`
  (`@me`, `none`; the search box's `assignee:`, `no:assignee`), as does `list_changes`, and
  `update_change` takes `assignee`. The page's sidebar has an Assignee part (the issue page's person
  picker, "Assign to me").

## Revert a landed pull request (#3014)

- `POST /changes/{id}/revert` opens a new pull request, the caller's (`Revert "<title>"`, "Reverts
  #n."), whose one commit (`Store::revert_branch`) sets every file the landed one's commits touched
  back to its base's, on the landed one's own head: landing it merges 3-way onto what landed since.
  It's reviewed and landed like any other. A landed pull request's page has a Revert button that
  opens it. `Store::squash` and `revert_branch` share the branch walk (`branch_paths`) and the tree
  edits (`tree_edits`).

## Watch a repo (#3020)

- `GET|PUT|DELETE /repos/{owner}/{repo}/watch` (GitHub's Watch): `all` writes a watcher's inbox row
  (`subscribed`) for every pull request and issue a person opens there (`inbox::opened`, in the
  write that records who; imports tell nobody), every comment, and every landing or close; `ignore`
  leaves only mentions (`inbox::put`, as a mute does); participating is the default. A person's own
  (`not_a_person` otherwise). The repo header has a Watch button (Participating, All activity,
  Ignore).

## The thirty-ninth review's fixes: revert, the inbox (#3023)

- A revert undoes what landed, never the pull request's own head: a rebased or squashed landing's
  commits aren't the head's, so a revert of one showed no files, conflicted on a file touched twice
  and couldn't itself be reverted. A landing keeps the head it landed onto (`changes.landed_onto`,
  the lander's and the queue's), and a revert sits on `landed_as` back to it; one landed before
  then is placed when it was a fast-forward or a squash, else `revert_unknown`. Reverting is a
  person's (`person_revert`, as reopening is).
- A watcher's news no longer turns an unread `assigned`, `review_requested`, mention or failed check
  into `subscribed`. A pull request's assignee is in its conversation (comments, diff comments, its
  landing or close). Ignoring a repo still lets through what's asked of you by name (assignments,
  review requests) and what you subscribed to yourself. A watcher's mail says opened, landed or
  closed rather than "commented".

## A public repo's pictures can't be filled by strangers (#3025)

- roll MCP's gap review 17 (item 9): any commenter could fill a public repo's 2 GiB of comment
  pictures in a day, and a bot's turn token could upload anywhere it reads. A picture now counts
  against the repo only once something there links it (a comment, a review, a description, release
  notes); one nothing links a day after it went up is deleted (`Code::sweep_attachments`, hourly,
  one node). Someone who doesn't write the repo uploads at most 20 pictures or 20 MiB a day there.
  A bot uploads only into the repo its turn works in (`bot_picture_elsewhere`).

## Milestones: the API (#3031)

- A repo's milestones (GitHub's; `milestones.rs`): `GET|POST /repos/{owner}/{repo}/milestones`
  (open ones soonest due first; `state=closed|all`) and `GET|PATCH|DELETE …/milestones/{number}`,
  each with its open and finished issues and pull requests counted. Writers make, change, close and
  delete them; titles are one per repo in any case; numbers aren't given again
  (`milestone_numbers`). `PATCH /work/{id}` and `/changes/{id}` take `milestone` (a number, or
  null; a pull request's timeline says `milestoned`/`demilestoned`), items show
  `milestone {number, title}` (read with the row), and both lists take `milestone=` (a number,
  `none`, `*`). MCP: `list_milestones`, `create_milestone`, `update_milestone`, and `milestone` on
  `update_work`, `update_change`, `list_work` and `list_changes`. The dashboard is next.

## Milestones in the dashboard (#3039)

- A repo's Milestones page (`/{owner}/{repo}/milestones`, linked from the issues list): open and
  closed tabs, each milestone's due date (past due in red), description and progress (finished
  over all of its issues and pull requests); its writers make one (`/milestones/new`), edit, close,
  reopen and delete it. A milestone's own page shows its issues and pull requests, open ones first.
  An issue's and a pull request's sidebar has a Milestone part (a picker of the open ones, "No
  milestone", "Manage milestones"; the `Dropdown` closes on a pick); the timeline says
  `added this to the v1 milestone`; both lists' search takes `milestone:3`, `no:milestone`.

## The fortieth review's fixes: revert, pictures, milestones (#3045)

- A pull request whose commits were on the branch before it landed (pushed there, or a stack's)
  reverts again: its landing records no `landed_onto` (it added nothing onto anything), so its head
  over its base is undone (#3023 answered `nothing_to_revert`). One squashed or rebased on its host
  is `revert_unknown` rather than a revert built off the branch.
- Pictures: people who don't write a repo hold at most 256 MiB of its pictures together, linked or
  not (they could fill its 2 GiB by linking theirs); one nothing links is kept a week, not a day (a
  comment drafted over days); a milestone's description links one too; the sweep goes on past a
  picture whose bytes won't go; comments, review comments and reviews are indexed by repo.
- Milestones: indexed (`changes`, `work_items` by repo and milestone); a due date is digits only
  (`2026-+1-+1` was taken); a PATCH refused for another field leaves the milestone as it was; the
  sidebar's picker reads the milestones when it opens (it read them as the page loaded); "past
  due" is the viewer's day, not UTC's.

## Sort the pull request and issue lists (#3047)

- Both list routes take `sort=created|updated|comments` and `direction=desc|asc` (GitHub's; the
  number breaks ties; comments are the conversation's, tracking and deleted ones left out) and
  `page` (from 1; `before` pages only the newest-first order, 400 otherwise); `list_changes` and
  `list_work` take them too. The lists' search boxes read GitHub's `sort:updated-desc` qualifier,
  and a Sort menu beside them sets it (Newest, Oldest, Most and Least commented, Recently and Least
  recently updated; back to in flight first, or the board's order); a sorted list keeps the
  server's order and pages by number.

## A repo's merge methods (#3049)

- A repo says how its pull requests may land (GitHub's "Allow squash merging", "Allow rebase
  merging"): `land_methods` (`rebase`, `squash` or both) and `default_land_method`, on the repo and
  through its `PATCH` (a default left out moves to the one left; none is a 400). A land, enqueue or
  auto-land request for a way the repo doesn't allow is a 400 `method_not_allowed`; a pull request
  lands by its own choice while the repo allows it, else by the default (`Code::land_method_of`,
  in `land_tip`), and `Change.land_method` says which. The repo's settings have a Merge methods row
  (a box each, and which is the default); a pull request's Squash toggle shows only where both are
  allowed.

## A repo's pictures: links looked for again, and a list to take one down (#3059)

- The sweep looks for a linked picture's link again once a day: one whose comment was deleted or
  edited away (a deleted review comment too, which keeps its text) stops counting against the repo
  and is deleted a week later unless something links it again (`checked_ms`, `unlinked_ms`). A
  repo's writers list its pictures (`GET …/attachments`: newest first, who uploaded each, linked
  or not, from outside or not, and the bytes that count), and its settings have a Pictures section
  to take one down.

## Every watcher hears, and only readers (#3063)

- A repo's watchers (`all`) heard only the first 100, in the write of the comment, landing or new
  pull request or issue itself, and one who lost access kept a slot. Now that write queues the
  news (`inbox_fanout`, with who it told already), and `Code::fan_out_watchers` tells every watcher
  who reads the repo then, 200 a write with a cursor past each page (a crash goes on from the last
  page), a couple of seconds after, on one node.

## The thirty-ninth review's rest: bots' pull requests, assignments in one write (#3066)

- A bot's pull request reaches the repo's watchers (`NewChange.announced_by`: the bot, as its
  comments name it), as GitHub tells watchers of a bot's; a person's still records `opened_by`
  (their own outcome rows), a bot's doesn't.
- An assignment, its timeline event and the assignee's inbox row are one write
  (`db::change_events_in`); a token that's no person's tells the assignee too (from roll).

## Repo collaborators: the access layer (#3078)

- A person given read, write or admin on one repo once they accept its admins' invitation
  (docs/code/collaborators.md; GitHub's outside collaborators): `repo_collaborators`, carried by a
  signed-in person's caller (`Caller::Owner.repos`, read on the request as their orgs are; never
  an owner token's, a bot's or an agent's), and `Code::permission_on` takes the higher of the
  owner-level permission and the grant, so reads, writes, settings, lists and search follow. It
  never reaches the owner (tokens, billing, bots, packages). Routes: the repo's
  `collaborators` (list, invite or change a level, remove or leave, accept, decline; audited) and
  `GET /v1/code/me/invitations`. The dashboard (a settings section, an invitation strip, an inbox
  row and mail) is next.

## Repo collaborators in the dashboard (#3085)

- A repo's settings have a Collaborators section for its admins: invite a person by their roll
  username at read or write, change a level, withdraw an invitation or remove someone (they lose
  the repo at once). The inbox has an Invitations strip above everything else: who invited you
  to which repo at which level, Accept (then a link to the repo) or Decline.

## A pull request's commits one by one (#3088)

- Above its files, a pull request lists its commits (GitHub's Commits tab), oldest first: each
  one's subject, author, age and id, a link to the commit with its own diff (the changeset
  page). Folded under its count, open at once for two or three; past 250, it says it shows the
  newest only. From the compare the page already reads: no new request.

## Saved replies (#3090)

- A person's own canned comments (GitHub's saved replies; `saved_replies.rs`,
  `/v1/code/me/saved-replies`, in their own session only): a conversation's comment box has a
  Saved replies menu beside the picture button (read when it opens) that puts one in the box
  (after what's written), saves what's written as a new one under a title, and deletes one. At
  most 100 a person; they go with the person.

## A diff on paper

A commit's or a pull request's page printed, or saved as a PDF:

- Long lines wrap. They were cut at the paper's edge without a word, in every unified diff.
- The menu, the diff's buttons and a docked bot's panel stay off the paper.
- Only what the page has drawn is printed. A file that's folded or not drawn says "Its 1,204 changed
  lines aren't printed.", and lines left out of a long file say so once, where they are. Before, each
  left an empty frame as tall as its lines: a commit of 153 files was 240 pages, 132 of them blank,
  and is 16.

## Next

Ranked by what a person notices first.

**State (2026-12-20): wound down on the user's word.** Nothing is in progress and no pull request
is open; everything above landed (through #3090). What's left is this list. The ones with a
known shape: an inbox row and mail for a collaborator's invitation (the inbox shows only rows of
repos its reader reads, so an invitation's row needs its own rule first), an open event or CI-log
stream ending when its reader is taken off a repo, saved replies in review comments' boxes, a
merge commit as a merge method (the lander refuses a merge in the line it replays today), and
resolving conflicts in the browser. Label colours wait on the user's word (AGENTS.md's colour
exceptions).

1. **What a GitHub or GitLab user misses first** (the thirty-sixth review, ranked):
   - A merge commit as a merge method (the lander replays commits; it makes no merge commit).
   - Milestones: a milestone by its title in search (`milestone:"v1"`), a milestone column in the
     lists, `milestone` webhook events; labels with colours from a repo catalogue (colours a person picks aren't among
     AGENTS.md's colour exceptions: the user's call first).
   - Repo collaborators: an inbox row and mail for an invitation; a collaborator's own bots; an
     open event stream ends when its reader is taken off.
   - Resolve conflicts in the browser; saved replies in review comments' boxes too.
2. **What people miss in repo browsing** (the twenty-second review's pass against GitHub and
   GitLab), most often hit first:
   - Search shows at most 500 matches.
   - No New or Delete branch (decided): in roll a pushed branch opens its pull request, and deleting
     one closes it; a branch made empty here would open an empty one.
   - A PDF is a download (see #2831).
   - No fork for a reader of a public repo; clone is HTTPS only.
3. **The fortieth review's rest** (#3023-#3039): a PR merged on its host as a merge commit could record it as `landed_as`; a
   recovered queue batch's member has no `landed_onto`; a revert doesn't check `landed_as` is still
   on the branch; milestone events aren't written in the milestone's write, issues get none, and a
   deleted milestone writes none; the milestone page lists 200 PRs and 500 issues without "more";
   `milestone:"v1"` by title; picture quotas count live rows (upload, delete, upload again).
   Against GitHub: a milestone when opening an issue or PR, milestones on list rows and a filter
   menu, sync with hosts, webhooks.
4. **The thirty-ninth review's rest** (#3008-#3020): an agent token's pull request (no bot, no
   person) reaches no watcher; an assignee who loses access stays named; a revert names nothing back on the original
   ("reverted by #N"), and a second click opens a second revert; no list of what you watch, no
   custom levels (releases are their own watch), no watching on creating a repo.
5. **The twenty-seventh review's rest** (#2774-#2781): a blame range's `before` is withheld on a
   fork's blame in lockdown.
6. **The twenty-sixth review's rest** (#2766-#2772): search context isn't merged server-side
   (consecutive matches each carry their neighbours to an MCP client); the table isn't searchable or virtualized.
7. **The twenty-fifth review's rest** (#2760-#2765): opening the editor runs the folder's
   last-change scan it doesn't use.
8. **The twenty-fourth review's rest** (#2746-#2759): a history filter by `since` reads on to the
   root (author times needn't fall along history); `#N` links whether or not it exists, and a
   mirrored host's `(#1234)` names roll's 1234;
9. **The twenty-third review's rest** (#2734-#2745): a squash-merged pull request's changeset has
   no "Landed from" (no head to find it by: the host's merge commit isn't stored); `/raw/…`,
   `/issues/new` and `/actions` from GitHub are 404s; expanding keeps no scroll anchor; the git id
   button's "copied" isn't announced.
10. **The twenty-second review's rest** (#2723-#2724): a failed review-file read has no test (blob
   reads have no fault hook to make one fail); "Owned by" links names no roll owner may have;
   `RepoIndex::lookup` repeats `definitions` and `references`' SQL; the touch button hides on a
   sideways pan too.
11. **The twenty-first review's rest** (#2716-#2721):
   - Names outside ASCII: the index reads only ASCII names (`[A-Za-z_$][A-Za-z0-9_$]*`), so the
     lookup stays ASCII until the index reads any script's (a rebuild of every index).
12. **The twentieth review's rest** (#2699-#2711), most harmful first:
   - The symbol panel answers only for the default branch (a change's head or an old tag shows the
     default branch's places, saying so).
13. **The nineteenth review's rest** (#2680-#2697), most harmful first:
   - A file windowed past 2,000 lines can't be selected whole (⌘A copies what's drawn): Copy is
     the way, and says so nowhere.
   - "Unrelated" histories on a repo past 200,000 changesets read as too far apart, and a first
     merge base for a change off main's line still walks on the async runtime (cached since).
   - Compare finds the head branch's change among the newest 200 open ones: ask by branch.
   - A selection as long as the file keeps every one of its blocks drawn; the window's row height
     is a guess (22 px) rather than a measured row; a long file's server page holds its first 128
     lines only.
14. **The eighteenth review's rest** (#2675-#2677 against GitHub, GitLab and Sourcegraph), most
   harmful first:
   - Blame's way back leads to a "binary" page when the older file was.
   - Compare: the list is first-parent only (a merge of 40 reads as one); the branches page has no ahead and behind (a
     walk per branch: wants a cached count).
15. **The seventeenth review's rest**, most harmful first:
   - Blame on a phone takes 224 px of 375; a range needs shift or a drag (no touch).
16. **The twelfth review's rest**, most harmful first:
   - Completeness: link cards for text in scripts Geist lacks (CJK, Arabic, Devanagari…), which
     draw as boxes.
17. **Calls still without a button:** none a person reaches for. The scan's rest are runners' and
   agents' (`createChange`, `heartbeat`, `postStatus`, `reportCheck`, `writeChangeset`), the
   operator's (`setTerms`, `accountStatement`, `rotateDataKey`), the apps thread's (`dataCopy*`),
   or used by the CLI's flows (`valuesDelta`, `unstored`, `ensureEnvironment`). Every contract
   route a person reaches for has a client now (#2447).
18. **Postgres:** password rotation (pg-control has no route) and a pooled connection choice
   (pooling is #2317).
19. **Other threads' dashboard work as it lands.** On the e2e rolld (rebuilt from main 986ba54680):
   `pv-restart.sh` under `systemd-run … -p MemoryHigh=6G -p MemoryMax=8G`, stopped with the
   dashboard when the drive ends; a signed-in person is `/tmp/polish-tour/{invite,accept}.mjs`.
18. Left as they are, with the reasons: generated notes saved as a release's body keep no outside
   mark (`list_releases` returns them as a writer's text: a writer chose to publish them, as on
   GitHub); a published release's watchers are told inside the
   publishing write (at most 1,000 rows, each a select and an upsert: bounded, and the rows can't
   miss the release); a release published, made a draft and published again tells its watchers
   again (its rows went when it became a draft); secrets' Base UI (155 KiB of its 1,090: its menus, toggle
   groups and dialogs show at first render; the secrets thread's UI, mid-review); storage's pages
   borrowing tasks' `ui.tsx` (Drawer, `iconBtn`, `LoadMore`, `Spinner`) and with it `tasks-api`
   (6 KiB) on a bucket; ⌘K putting a service ahead of the Services page for "services" (it ranks
   the same way for every kind).
19. Also left as they are: the agents page, 2,185 KiB (713 gzipped), the heaviest by
   far: Base UI 194 KiB and the motion library 126 beyond Home, which its design calls for
   (docs/code/agents-design.md; the agents thread's); `agents-api` on every page (21 KiB, mostly the
   stream decoders the agents row needs; the agents thread's file, regenerated with its fixtures),
   `queues-api` (4; its call layer would move with its two calls), `provider-logos` on Home (12; the
   three marks shown are 5 of it, and the file is generated), `hosts.ts` on Home (4.6, for
   `hostName`; the hosts thread's file). Measure with `tools/srctop.cjs` over the
   chunks the manifest says a route loads (`review-1204/closure.mjs`; a route's key is
   `src/routes/…?tsr-split=component`, so `routes/dashboard/index\.tsx` is Home).

Looked at and fixed on 2026-12-05, driving the last of the 12-04 flows on real daemons (previews'
own `scripts/preview-cost.sh` kept running, people signed in through a mail outbox):
- A preview's notes: a project developer who can't push to the repo got `@` suggestions that
  mentioned nobody (no mail, plain text). Previews counts such a member's words for mentions in
  #1878; the dashboard shows a mention as roll mails it (a member's words, never a guest's; never a
  viewer's handle).
- A restore point put a search branch back without its credentials (the preview failed with
  "reset it"): previews' bug, fixed in #1878.
- Preview rules: the subset, relations and masks fields grew when they were taken in on blur,
  so a click on "Estimate its size" right after typing landed nowhere. They keep the typed
  height. "About 1 rows" says row; the estimate's 409 names the row ("shop-db is asleep"), not
  roll's ref.
- Search's client was on Home (not on every page, as Next said: the entry's chunks never had it).
  `workspace-resources` listed clusters through `searchApi`, which brought the whole client and its
  relevance tooling. The three calls the canvas makes and `formatCount` are `search-clusters.ts`,
  and `search-api` is in `SHELL_PARTS_ONLY` (#1882). Home's closure went from 879 to 864 KiB (305
  to 300 gzipped), measured on `vite build --manifest` of each.
- MCP's #1875, driven on a rolld from main with it (the fake upstream sending a card): a recorded
  call's row says `card ×1` without a reveal, an older record says nothing, and the Settings tab
  holds health, limits, hook and masking. Both tabs hold at 390 px. Nothing to change.
- The sweep and axe over every page in both schemes, on main with this week's work (#1884): the
  secrets keys' `role="table"` carried `aria-multiselectable` and the select-all checkbox (axe
  critical; the table holds rows only now), `text-faint` and `text-danger/80` text under 4.5:1 on
  secrets (older, shown by new data), and connection strings and the enterprise audience cut
  with no way to read them whole (on hover now). Both scans clean after.
- Secrets' bulk Move, by hand (#1892): moving onto a folder that already had one of the keys
  closed the bar, cleared the selection and moved nothing (its question was taken for done); it
  asks "Replace and move" now, tested. A folder whose keys are all in folders below said
  "Staging has no secrets yet" beside a tab saying 4; it names the folders. On a phone a change
  request hid a set value's dots, so "after" read nearly empty beside "now not set".
- With roll's API down (vite with no rolld behind it, every main page after 15 s): four wordings
  ("Can't reach roll's API… check the network", "Can't reach rolld… Is it running?", "rolld isn't
  running… cargo run -p rolld", "roll queues isn't reachable…"), and the developer's `cargo run`
  shown to everyone, roll.sh included. One `Offline` now: "Can't reach roll", the API's address,
  Try again; how to start rolld (and queues', streams' and tasks' notes) only in a development
  build. The errors thrown say the same. `conventions.test.ts`'s cut-`<code>` check timed out at
  load 80 parsing every file; it parses only files with a cut `<code>` now.
- My own flows from today held to the keyboard and to tests: the secrets bulk bar's fields did
  nothing on Enter; Enter moves (or adds tags) now, never "Replace and move", which waits for its
  button (in bulk.test.tsx). A certificate sync's row following its first push got its test
  (syncs.test.tsx, failing with the poll taken out). Code hosting's "Bring in a repository"
  (42441fb5ba), driven on a local Forgejo: it imports and lists the repository; a connection whose
  token stopped working answers "Try again" forever with no way to give it a new token, which went
  to the hosts thread with roll.sh in a self-hosted name check and a tall empty picker on a phone.
- The sweep and axe at 09:00 (after secrets' #1915 and apps' review-16 batch), the sweep now also
  catching text an `overflow: hidden` box cuts with no ellipsis (#1930): search's usage table cut
  its last two columns on a phone (it scrolls now), `Stats` broke an address inside its port (an
  address figure is smaller on a phone), secrets' transit endpoint ran out of its panel, and
  NoSQL's host id was cut with no title (not transient after all). #1915's CA revocation reasons,
  driven: nothing to change. An axe contrast hit on Storage was a `rise` fade read mid-animation;
  the axe script runs with reduced motion now.
- The project page's first load, measured on `vite build --manifest` (#1916): 140 chunks, 1,402 KiB
  (480 gzipped), with apps' domains, roll MCP's upstream review and the whole access client in it
  before any click. Project settings and the new MCP server sheet load when first opened, and the
  link kinds (`LINKABLE`) are a module of their own instead of the variables editor: 117 chunks,
  1,169 KiB (409 gzipped). Every page's shell and Home held steady (734 KiB minified; 869 raw).
- The project canvas again, by source (`tools/srctop.cjs` over a `--sourcemap` build): the Add
  menu's two sheets were in its first load. New service (its builds, the import panel, and through
  it search's, storage's, NoSQL's and Redis's clients for an import's links) and Add a repository
  (the picker, code hosting's connections). They load 3 s after the canvas is up, once the browser
  is idle (`useWarm`), or on first opening: 118 chunks, 1,178 KiB (415 gzipped) became 94, 1,019
  KiB (356); Home is unchanged. Driven: both open from the dock and `?add=repo`, and both are fetched at 6.6 s with no
  click.
- By hand after the 06:00 sweep: code hosting's connections, on a real Forgejo 11 on loopback
  (`ROLL_CODE_HOSTS_ALLOW_PRIVATE=1`, `review-1205/hosts.mjs`): connecting works, the token never
  shows again, and a home without `ROLL_SECRET_KEY` is told so. A dead end after connecting (no way
  to bring a repository in from the owner page), Forgejo named "Gitea" and the bare `hc_` id went
  to the hosts thread. Secrets' expiring approvals: "An approval counts for 7 days" stood on every
  open request, approved or not; it shows once a request has an approval that could run out.
- The sweep and axe again on 2026-12-05 06:00 (after the git-host Remote pane, secrets' approver
  mail and MCP's search mode landed): a stream's HTTP endpoint was cut on a phone with no way to
  read it whole, and so were about 30 more `<code>` values across the app (ids, commands, URLs);
  they show whole on hover now. The credentials shown once (tokens, signing secrets, share links,
  client secrets) wrap whole instead, never copied into a tooltip (owner.test.tsx counts a review
  app's secret once on the page, and caught the first try). `conventions.test.ts` fails a new
  `truncate` `<code>` without a `title`. A key's read line in light mode was `text-faint` (axe).
- Apps' traffic between services (#1824), driven with two services in Docker (`api` serving,
  `caller` fetching it every second, in a `flows` project): two cards placed side by side put the
  rate on top of a card's numbers; it sits just outside the pair when the middle is on a card. A
  phone's list showed no calls at all; it lists them under the cards. The numbers didn't say who
  called whom; they're headed "caller → api".
- A certificate sync end to end, on secrets' `ROLL_SECRETS_SYNC_FAKE` (a66d0cf703) with a fake
  Cloudflare (`review-1205/fake-cloudflare.mjs`): Create, the first push, Run now, a refused token
  and Delete with "also remove it" all reached the fake as they would Cloudflare. A new sync's row
  said "pending · never synced" after its push had worked until the page was reloaded; it reads
  again while one is pending. A refusal showed only "403 Forbidden 10000"; it says whose
  credential was refused and what it needs. "error 5m ago" was the last success's time; it says
  "last synced".
- Apps, by hand (#1896): on a phone a variable's value was cut to "pr…" beside its name while a
  roll secrets one wrapped; it takes its own line now. Its mask drew a value's length (4 to 12
  dots); apps changed it to one mask for every set value.
- Search's app preset, by hand (#1897): after "Create index" the list said "No indices yet" beside
  "catalog is ready" until the panel closed; it's listed at once. Its request ran off a phone's
  edge; it wraps.
- A certificate sync's form: its preview said "It would push 1 name"; it says the key's
  certificate, private key and chain go. Two keys say "One key only" instead of only greying the
  buttons.
- roll code's client was on every page, not only through the shell's four calls: the code routes'
  loaders (`codeApi.prefetch`) and the changeset and commit pages' titles (`firstLine`,
  `shortId`) sit in the entry, which only splits a route's component. Its call layer is
  `code-call.ts`; the shell's calls and the loaders' early GETs are `code-shell.ts`; short ids
  and first lines are `code-names.ts`; GitHub's calls in the agents' new project load the client
  when first asked. `code-api` is in `SHELL_PARTS_ONLY` and out of the route definitions' allowed
  imports. The entry every page loads went from 448 KiB (144 gzipped) to 438 (141): code-api's
  9.6 KiB minified out, 1.2 KiB of the small modules in; Home's closure from 874 KiB (305) to 866
  (303). Measured by source (`tools/srctop.cjs` over a `--sourcemap` build), not by chunk name: on
  main the client sat inside the entry's own chunk. `hosts.ts` (4.6 KiB) is still on Home.
- ⌘K, against Linear's command menu: it knew pages, projects, a project's secrets and resources,
  so "new", "settings", "token", "sign out" and "shop logs" found nothing. It lists a project's
  own pages, the access pages and the shell's actions now (#1948). Escape did nothing while places
  were listed (the dialog's Escape waits on an expanded combobox), so the palette couldn't be left
  by keyboard once something matched; it closes now. The other comboboxes in dialogs (secrets'
  and apps' references, the agents' palettes and pickers) each handle Escape themselves. The
  harness's alternating empty answers were that bug, not the search.
- A canvas sheet opened before its code arrived (on demand since #1951) slid the Inspector in
  empty for as long as the chunk took. New service, Add a repository and Add an MCP server show
  their own head (it closes) over skeleton rows until then (`SheetLoading` in inspector.tsx),
  checked with the sheet's module held back 2.5 s. The MCP server sheet and project settings
  warm with the Add sheets now; settings had loaded only on its first click.
- The sweep at 15:15 (after #1946–#1956 and other threads' afternoon), now over a search
  cluster's 15 tabs too (they open by hash; the sweep had seen only Overview): Performance's two
  pickers ran 34 px off a phone (they wrap). Search's tabs grouped by job (#1949) read well at both
  widths. A stream's and a Postgres project's card and ⌘K row opened the product's list, though both
  pages open one from their address (`?stream=`, `?project=`); they open that one now.
- Copying over plain http (this server's own preview links, a roll on its LAN address): the
  Clipboard API exists only in a secure context, and 29 copies called it directly, so they copied
  nothing and some still said Copied. Every copy goes through `copyPlain` (lib/clipboard.ts:
  a selection and the copy command where there's no API, connect-agent-body's fallback shared),
  which rejects when neither worked, so "Copied" shows only for a copy. A codemod moved them
  (`review-1205/clipboard-codemod.mjs`); `conventions.test.ts` fails a `navigator.clipboard` outside
  lib/clipboard.ts. Checked by copying the install command from `http://172.17.0.1`.
- axe in both schemes after the 15:15 sweep: every page clean, search's tabs and a stream added
  to it. Search's console, with its suggestions open (Ctrl+Space; a static scan never opens them):
  a textarea carried `aria-expanded` (critical), the list had no name, and each option held a
  button. The editor names the open list and its pick (`aria-activedescendant`), the list is
  "Suggestions", and the option takes the click itself. #1937's rotator form reads right; its
  "Test each new value" says why only on hover, and the list shows "tests each value".
- roll secrets' client was on Home for four calls (findings across projects, recently deleted
  projects, recovering one). Its call layer is `secrets-call.ts`, Home's calls `secrets-home.ts`,
  and `secrets-api` is in `SHELL_PARTS_ONLY`: Home's closure went from 870 KiB (304 gzipped) to
  856 (300), measured by source. Home's "Secrets to fix" and recovery read the same answers.
- #1933's SSH key proof, driven as a person (`review-1205/sshproof.mjs`: an invite from the mail
  outbox, the code signed in, a throwaway ed25519 key, the shown `ssh-keygen -Y sign` line run for
  real, its signature pasted): the key is added and proved. The prompt said "this key" even after
  Prove on one of several; it names the key now (#1965). The first try crashed Account: a
  `useState` added after the section's early `return null`, which no check caught (the dashboard
  has no lint). `conventions.test.ts` fails a hook called after a component's or hook's first
  return now, proved on that mistake; today's code had none. #1929's replay frames want a
  recorded session with an iframe and a canvas, and previews' own tests hold them.
- The project canvas measured again by source after the day's splits: its own share is 190 KiB
  minified (343 this morning). A preview replay's player (`preview-recording.ts`, 11.8 KiB) was in
  it for one constant previews-api took from it; that constant lives in previews-api now:
  1,015 KiB (355 gzipped) became 1,004 (351). A tasks tenant's own page, Next's first item, turned
  out not to be possible (above).
- A tasks tenant other than `default` linked to the tasks page, which is the default's: its card's
  Open, its Home row and its ⌘K row showed another tenant's data. A resource may have no page now
  (`href` optional): such a tenant has none, and its inspector says the tasks page is the
  default's and makes the tenant an API key (`POST /_roll/tenants/{id}/keys`), shown once, wrapped
  whole. Driven on a second tenant: the key copies, and the tenant's own API answers 200 with it.
- axe with ⌘K open (`review-1203/axe-open.mjs`; the page scans never open it): the picked row's
  hint ("Stream · shop") failed contrast in both schemes, on desktop and phone, since ⌘K first had
  hints; in light mode on a phone the Recent label and a suggestion pill over the page did too.
  Hints and the label are `text-muted`, the pills sit on the panel like the list. Clean in all
  eight runs after.
- The sweep at 21:05 (after secrets' #1969 and apps' #1958): every page clean at both widths. Their
  dashboard parts read right by hand (a sync's sensitive keys as a Health finding; a deployment
  whose link credential is ending, with Redeploy). Home's "Secrets to fix" printed findings by
  their ids ("exposed: also in development", and now `sync_holds_sensitive`); it says what Health
  calls them ("Exposed", then the detail), from `lib/secrets-issues.ts`, a `Record` over every
  issue, so a new one without a name doesn't compile. The hooks-order check timed out at load 50
  parsing 400 files; it parses only files a top-level function could fail in (none today).
- Home's first load after #1977 was 856 KiB (300 gzipped), and `@base-ui/react` the largest part
  of what it loaded beyond the entry (79 KiB minified, the floating layer under it 13 more). Two
  modules brought it: the shell's dialog (⌘K, a confirmation, signing in again, the keys list:
  always mounted, closed) and Home's Connect an agent popover. The shell's dialogs load on their
  first opening or once the page is idle (`components/lazy-dialogs.tsx`, `useKept` its own
  `agents/ui/kept.ts`); Connect an agent is the same button until its popup's code is there
  (`connect-agent-popover.tsx`), a press opens it as it arrives and keyboard focus moves onto it.
  Home: 856 KiB (300 gzipped) became 734 (255); Storage 864 (299) became 790 (274), and every page
  without dialogs of its own the same. `conventions.test.ts` fails a Base UI import the shell or
  Home reaches, proved on the old ⌘K wiring. Driven on a production build (vite's dev server at
  load 50 was too slow to time): ⌘K at once, `?`, Escape, Connect an agent pressed while its code
  was held back 1.5 s (it opens as it arrives), by keyboard (focus kept; Enter opens).
- The entry every page loads, by source (431 KiB after this): React DOM 202 KiB, TanStack Router
  75, seroval (the server's data for hydration) 23, React 8; roll's own about 40, of which the
  brand package was 16: the Horizon mark took `resolveColor` from the globe's engine, and
  `@roll/brand` declared no `sideEffects`, so the dot field and the globe came with the barrel.
  `resolveColor` is `packages/brand/src/color.ts` and the package is side-effect free: brand on
  every page 16 KiB became 6.8, the entry 440 KiB (142 gzipped) became 431 (139), Home 734 (256)
  became 729 (254). The marks, the globe on sign-in and the not-found page render as before.
- The sweep and axe at 01:06 on 2026-12-06 (after code hosting's parity #1905, code CI #1971,
  previews' sessions #1963, secrets' Kubernetes dialog #1964): every page clean at both widths and
  in both schemes, ⌘K open too. Previews' new session list reads right (a row per kept visit, why
  in words, the replay and "Note this moment" under it) and keeps the replay player off the canvas
  (its import is a type). Four "failed to fetch" errors were vite's dev server still warming up as
  the sweep began (clean on a rerun, and the same at 15:15 before any of this).
- The project canvas's Base UI (113 KiB of its 1,004): two modules brought it, the deploy review
  (always mounted, closed) and a card's More menu (only shown once a card is picked). The review is
  a `ShellDialog`; the menu is `resource-menu.tsx`, loaded with the canvas's other on-demand parts,
  the same button inert until then. The canvas: 102 chunks, 1,004 KiB (353 gzipped) became 95, 846
  (296). `conventions.test.ts` checks the canvas's first load for Base UI too (one import walk now
  serves both checks), proved on the old menu import. Driven on a production build: a card's More
  opens its menu (Remove from project), its chunk loaded on demand.
- Search's cluster page (1,077 KiB, 363 gzipped, the third heaviest): its Indices and Settings
  tabs' panels (data streams, templates, new index, migrate, import, the index browser, browser
  search, API keys, remotes, the audit log) loaded with the page, though eleven other tabs already
  loaded with their own code. They load with that code now (`onDemand`, warmed once the cluster is
  read); the ones a click opens (new index, migrate, import, an index's browser) have their own
  skeleton, so the tab never falls back to its loading state. `parseAllowList` brought apps' whole
  client (20 KiB) for one function; it's `lib/allow-list.ts` now. The page: 1,077 KiB (363) became
  921 (319). Driven on a production build: Indices, New index, an index's browser and Settings'
  panels all show; no errors.
- An app's service page (1,020 KiB, 350 gzipped, the fourth heaviest) loaded New service, its
  import panel, the Inspector and code's, storage's and search's clients: the deployments tab took
  `PlanDetails` (a build plan's rows) from `new-service.tsx`. The plan is
  `components/apps/plan-details.tsx`, its rows and labels `workspace/sheet-rows.tsx` (the Inspector
  re-exports them). The page: 1,020 KiB (350) became 889 (301). Driven on a production build: every
  tab renders, and New service's plan step still shows.
- Every page measured again after #2008 (agents 2,186 KiB; secrets 1,090; search's cluster 921;
  apps' service 889; access 875; previews 858; the canvas 847; account 809). A project's Previews
  tab loaded a preview's sheet (89 KiB, with the replay player and apps' client) and the preview
  rules dialog (46 KiB, with secrets' client) before either was opened. The sheet loads once the
  list is up and the browser idle, or when a preview is opened (a skeleton in the Inspector until
  then); the rules dialog is a `whenOpened`. Previews: 81 chunks, 858 KiB (284 gzipped) became 57,
  578 (198), and Base UI left its first load. Driven on a production build: Rules opens "Preview
  rules" and closes on Escape, both chunks loaded on demand.
- Access (875 KiB, 291 gzipped) loaded what only a click shows: an MCP server's registration and
  review (`mcp-upstream-admin.tsx`, 41 KiB), a grant's and a new machine client's rules builder,
  and the operator's enterprise panel (with accounts' client). They load once the page is idle or
  when first shown (`onDemand`, each with its own fallback). Access: 875 KiB (291) became 791
  (269). Driven on a production build: Enterprise sign-in shows, Add opens a server's
  registration, the three chunks loaded on demand.
- Account (809 KiB, 276 gzipped) loaded access', apps' and previews' whole clients for SSH's address,
  a person's note mail and an admin's enterprise sign-in. `sshInfo` is apps' shell part now
  (`apps-services.ts`), the mail calls `previews-mail.ts` (each client holds the same functions),
  and the enterprise section loads when an admin's page shows it. Account: 809 KiB (276) became 735
  (251). Driven signed in (a mail outbox): SSH keys and Preview notes mail show; no errors.
- Every page's first load, measured together after #2000 (`vite build --manifest`, each route's
  own key, KiB minified / gzipped): agents 2,185 / 713; secrets 1,186 / 411; search's cluster
  1,077 / 363; apps' service 1,020 / 350; access 874 / 291; previews 857 / 283; the canvas 846 / 296;
  account 807 / 276; Storage 786 / 273; tasks 769 / 260; code 731 / 257; Home 730 / 255; search
  723 / 252; NoSQL 706 / 247; queues 707 / 246; databases 699 / 241; streams 698 / 241; Redis
  695 / 242; logs 534 / 181; a public repo 499 / 170. Next is ranked from it.
- Secrets' view loaded its nine dialogs and the history drawer with it (link, reach, history,
  import, share, ESO, decoy, hosts, request), each mounted closed and opened by a click. They load
  on first open or once the page is idle now (`whenOpened` in `components/lazy-dialogs.tsx`: only
  `env-view.tsx`'s imports changed, the dialogs themselves didn't; the secrets thread agreed). The
  page: 144 chunks, 1,186 KiB (411 gzipped) became 135, 1,089 (381); Base UI's core stays for the
  menus, selects and switches it shows at once. Driven on a production build before the warm-up:
  Paste .env, Link a resource, Request a value open and close on Escape, History opens. Escape
  doesn't close the History drawer, on main as before (its Close does); sent to the secrets thread.
- The sweep and axe at 04:30 on 2026-12-06 (after access's signed-in admin #2012 and refusals
  #2003, apps' review-17 fixes #2010, code CI's decisions #1858): every page clean at 390 and
  1440 px but access's audit log, which hid on a phone what each call did (100 rows clipped, 100
  cut): a row wraps there now, the action on a line of its own, whole. axe in both schemes: the
  audit log's Decision and "Which calls" selects had no name (critical); they're labelled (#2019).
- Previews' flows (#2005) in Preview rules, driven on a production build with the flows routes
  answered from a fixture (`review-1206/flows.mjs`): on a phone a flow's last run was `shrink-0`
  and pushed past the dialog, a step's Take out fell to a line of its own, the name field cut a
  name its 40 characters allow, "1 steps", and Delete removed a flow in one click. Rows and steps
  wrap, the name fits, and Delete asks in roll's own dialog, which opens over the rules and closes
  alone on Escape (#2024; the previews thread was told).
- Access's signed-in admin (#2012), driven as a person on a rolld from main with an operator token
  (`review-1206/admin.mjs`: an admin invite, the code from the mail outbox): Home, Tasks (the 401
  loop's page), Storage, People, Access, Account and Agents all stay put, with no 401 and no trip
  to /signin, reloads included, and /dashboard/testers goes to People. Nothing to change.
- Tasks' and Storage's first loads, by source: Tasks loaded its nine tabs and the three drawers a
  row opens; Storage its Access keys, Roles (and through Roles' `iconBtn`, tasks' `ui.tsx` and
  `tasks-api`) and Usage; the storage console's sign-in brought the 34 KB IAM client for two
  password helpers (`lib/storage-passwords.ts` now, re-exported). Tasks 769 KiB (260 gzipped)
  became 717 (249), Storage 786 (273) became 733 (257), about Home's (#2025). A bucket's page
  loaded Settings and its panes, Usage, and `keys.tsx` for Connect's snippet: 840 (289) became
  783 (272) (#2027). Driven (`review-1206/tabs.mjs`): every tab opens, and once the page is idle a
  click fetches nothing.
- Home's Resources row for Services linked to `/dashboard/apps`, which never existed: a 404 since
  #1512. Services is a page there now, every service across the projects from the workspace store
  (no new call), each opening its own page, with Add a service when there are none; ⌘K lists it
  (#2029; the apps thread was told).
- The sweep and axe at 07:20 (after #2005, apps' #2020 and the above): the audit log's resource and
  who columns were cut with no way to read them (a title now), and Tasks' function filter had no
  name (axe critical; Tasks' tabs are new to the scan). Unnamed selects came up twice in a day, so
  every one was found (the queue filters on Dead letters and Messages, queues' vhost picker,
  Postgres's version and branch, an argument's value) and `conventions.test.ts` fails a native
  `<select>` with no name: no `aria-label`, `aria-labelledby` or `id`, and no `<label>` (or a
  `Field` that renders one) around it (#2032).
- Orgs, billing, `/dashboard` and the GitHub-like pages (#1996), swept and scanned the hour they landed
  (the harnesses moved to `/dashboard` and took in the new org, billing, owner and repo pages): every
  page holds at 390 and 1440 px. `/dashboard/…` is a 404 now, by the stack's own choice (roll
  isn't released, so no redirects). axe found an owner's header facts in a `<dl>` with no terms (a
  list now, #2037), and an empty, nameless link in every README heading whose `#x` went nowhere: the
  API renders heading ids as `user-content-x`. The code-hosting thread is fixing the heading
  anchors in `render.rs`; a README's own `[Install](#install)` links reach their headings in the
  dashboard, on a click, on load and on back and forward (#2038).
- Access's review before a policy save (#2023), driven with the what-if answered from a fixture
  (`review-1206/whatif.mjs`): Save waits for the replay, Escape puts the field back unsaved, Save
  saves. On a phone a changed request's route ran out of the review's panel and lost its last
  segment; it wraps (#2039).
- Orgs as people use them (#1996), driven on a rolld from main (another thread's build, linked, on
  a copy of the home) with a mail outbox (`review-1206/orgs.mjs`, `orgs-check.mjs`): grace made an
  org, invited bea by email, bea accepted from her own browser, grace switched to it. An org's Home
  still read every project for its secrets to fix (grace's own `shop` key), its setup checklist,
  attention, ideas and recently deleted; they read the context's projects now (`inContext()`,
  tested). Leave and Remove a member were one click though they end leases and confined tokens;
  they ask in roll's own dialog (the public frame mounts its own `ConfirmHost`). The only owner was
  offered Leave the API refuses; same-named orgs read alike in the switcher; an invite's link was
  cut (#2048). Billing answers 503 `billing_off` here, so its pages weren't driven.
- The entry every page loads grew 433 KiB to 473 with #1996, by source against the commit before:
  the public header (in the entry for route skeletons) took an account menu that imported the orgs
  seam and through it the merge queue's whole view logic for two permission helpers. Those are
  `lib/code-perms.ts`, the menu loads its orgs when it opens, and the shell guard covers the public
  header: 462 KiB, Home 782 to 772 (#2049). The billing month on Home, the sidebar's billing view
  and the switcher show at once and stay.
- New organisation and an org's rename said `roll.sh/name` on a self-hosted install; they use #2015's
  `useSiteHost`, and `conventions.test.ts` fails a `roll.sh/` in a component outside marketing
  (#2053). The sweep and axe on main at 11:50 (after #2015, #2048, #2049, search's #1972): every
  page clean at both widths and in both schemes, but the README heading anchor the code-hosting
  thread fixed in `render.rs` (#2050; the local rolld predates it).
- Previews' 26th review (#2035) reworked the flows editor (a flow read again with its values when
  opened, "(a value is set)" in the list): driven again at both widths, nothing to change.
- Billing with billing on, for the first time (`scripts/billing-fakes.mjs`, the local Stripe and
  machines stand-ins, `sk_test_` only): bea and ada upgraded Free to Pro through its Checkout and
  the plan, cap, table and the sidebar's card followed. Back from Checkout (`?checkout=done`) the
  page said nothing, kept the parameter, and would have read Free if Stripe's webhook trailed the
  redirect; it says "You're on Pro now", reads again until the plan changes, and drops the
  parameter (#2058, tested).
- Moving a project into an org or out of one was a click, though either changes who reaches it
  (org members get its base role; leaving ends their leases and confined tokens). Both ask and say
  so (#2059).
- An org's billing as its owner, and billing's whole lifecycle, on the stand-ins (bea's org: Team
  through Checkout; usage fed through the machines feed past the included $100; a failed payment,
  the invoice paid, the subscription cancelled): overage, a projection held at the cap, the day the
  cap is reached, spend by machine, a settled statement, the past-due banner and the fall back to
  free all hold. Reached from an org's settings, its billing kept the person's own context (the
  sidebar's card said their own Pro beside the org's Team); billing follows the page's owner now,
  as projects did (`useFollowScope`, #2062). A failed payment showed only on billing and Home; the
  sidebar's card says it on every page (#2064). The drives keep each person's session now
  (`review-1206/lib-head.mjs.txt`), so sign-in codes aren't spent.
- Billing and the org pages with real data at 390 and 1440 px, dark and light, with axe
  (`review-1206/phone-billing.mjs`): on a phone the spend table hid what a machine was (it goes
  under the resource now); the past-due banner was an `<li role="status">`, a list with no item in
  it to axe (serious; the wrapper is the live region now), and on a phone its words were squeezed
  beside its button; members' names and addresses were cut with no title, and your own row on
  People squeezed your name to "bea y…" (#2066). Every one of those pages is clean after.
- Previews' flows on a copy of their data (#2068): a run that couldn't use copies says why under
  its flow, and one that did says "on a copy of the data"; driven at both widths, nothing to change.
- roll CI's pages (#2076), driven with real runs: a change on a local repo with two `roll.toml`
  checks the Docker runner ran (`test`, 400 coloured lines and a pause; `lint`, failing with exit
  3), then the repo's CI tab, both runs' pages and the change's checks at 1440 and 390 px in both
  schemes (`review-1206/ci.mjs`). The tab and the run pages are clean. On the change page a failed
  check's log excerpt scrolled sideways in its narrow column out of a keyboard's reach (it wraps
  now), a diff's file frame that scrolls couldn't take the keyboard (a labelled, focusable region
  now), and light mode's comments, strings and diff line numbers were under 4.5:1 (a step darker
  in light only) (#2083).
- access's token list searching on the server (#2074) invites pasting a token to find it. The
  browser turned a pasted token into its hint only when the box held exactly a token: a config line
  (`ROLL_TOKEN=rlt_…`), a header, quotes, roll's longer prefixes (`rlph_`, `rlbt_`, `rlmc_`,
  `rpb_`) or a cut-off paste went out whole in the URL's `q`. A whole secret anywhere in the text
  is sent as its hint now, any other run of a secret's characters is dropped to its prefix, tested
  (SECURITY, #2088; the server-side scrub is the access thread's).
- previews' project sessions list (#2079), driven with its route answered from a fixture: the
  Previews header's buttons pushed Rules off a phone (they wrap), main's session read "main main",
  and a session's cut error had no title (#2090).
- previews' flow checks and failed results (#2092): the list and editor say where and why a flow
  failed; on a phone a typed value was squeezed to "a val" beside the new Add a check (its own line
  now, #2105).
- search's "From a roll stream" (#2063) asked for a stream and topic as blank text: it offers the
  person's streams and the chosen one's topics as they type, any name or id still taken (#2106).
- A real flows run, at last (previews' e2e kept on main fb9f912eb2 after #2102 and #2110): a
  passing flow and one checking for an element that isn't there, run on main's preview, then on
  the change's after a push (`broken_on_main`). Driven in the Rules dialog, the preview sheet and
  the change page, at 1440 and 390 px in both schemes (`review-1206/flows-real.mjs`,
  `flows-results.mjs`). On a wide dialog a failed run's reason wrapped right-aligned into a ragged
  block (its own line under the row now), and the run's one reason it couldn't use copies of the
  data was said under every flow (once under the list when it's the same). axe found two things
  under 4.5:1 that fixtures never showed: the change page dimmed stale and dismissed reviews to
  2.9:1 (their chip says it; no dimming) and an opened preview row's subtle text was 4.24:1
  (muted there) (#2117).
- axe over real data (`review-1206/a11y-real.mjs`: 26 pages against the e2e's kept rolld, both
  schemes): the Databases page's SQL box had no name, and secrets' "+2 previews" header note,
  shown only when a project has preview environments, was 2.07:1 (#2119). Every page is clean after.
- A reply to a preview's note on the change page read "Reply on the preview · `rv_n8ccm8ne32vrf1`":
  it names the note by its words now, linked to it in the timeline (the body, previews' and code's
  contract, is unchanged; the helpers are `lib/preview-replies.ts`, #2122).
- apps' RabbitMQ template (#2108) sat in the Add list beside roll's own Queues with nothing to tell
  them apart ("RabbitMQ-compatible vhost" against "RabbitMQ 4 message broker"): "RabbitMQ-compatible,
  run by roll" and "Your own RabbitMQ 4 broker" now (#2124). Code hosts' merge-request authors
  (`ChangeAuthor`, "ada on GitLab") and GitLab's rotate hint (#2111) read well.
- The keyboard, against the e2e's kept rolld. Tabbing through 24 pages (`review-1206/focus-real.mjs`,
  each focused control's look against its unfocused one): a preview row showed nothing focused.
  Tailwind 4's `outline-none` sets the outline's style to none, so `focus-visible:outline-2` drew a
  styleless outline; four places had it (preview rows, notes, sessions, automation templates), and
  a conventions rule now fails on the pattern (#2127). Escape and focus going back
  (`focus-return.mjs`): the ⌘K palette closes from its own Escape, and Base UI only gives focus back
  when it closed the dialog itself, so focus fell to the page's body; every `DialogSheet` now gives
  it back to what opened it, however it closed (#2128).
- Every overlay with a scrim is a modal dialog now. Five were hand-rolled with no role, no name and
  no focus handling, so Tab walked the page behind the scrim and closing them left focus nowhere:
  tasks' and storage's detail drawer (#2131), the phone's navigation (Escape didn't close it either),
  a repo's Go to file and its `?` keys sheet (#2132), and roll code's token sign-in (#2140). They
  share `components/use-modal.ts`: focus in and kept there (past an `inert` closed menu), Escape
  closes, focus back to what opened it; no Base UI on those pages. Their scrims are `--scrim`.
- apps' template password rotation (#2125): Rotate is off before a deploy and now says why, and
  "0 redeployed" is "nothing links it yet" (#2143).
- previews' linked sessions (#2130) took `?of=` and `?session=` from the address into API paths.
  `encodeURIComponent` keeps dots, so `of=..` walked the browser's call to another route of roll's
  API with the viewer's session (GETs only, the answer dropped). `lib/api-path.ts` refuses a dot
  segment in any spelling where requests leave the dashboard (`roll-api`, `code-call`, previews'
  replay fetches), and the route takes only `pvs_…`/`pv_…` ids (SECURITY, #2148). My first try threw
  while rendering and showed the next bug: a page's error under the dashboard's frame drew a whole
  second frame inside the content area (`InFrame` under a layout that had drawn `AppShell`); inside
  a frame it's only the content area now (#2149).
- previews' flaky flows (#2120): a second try's first failure is on a line of its own, not in the
  row's right-hand slot; "failed twice" for one reason; "failed on timing at" (#2150). Its session
  filters (#2130) wrap at 390 px and pass axe; light mode's red text was 3.9:1 on its own tint in
  every error box (`#bf160c` now), and a failed load also said "No kept session matches" (#2153).
- Every request to roll's API checks its path now, not only the two call layers: `apiUrl(path)`
  (`lib/roll-api.ts`) for the 26 direct fetches and the upload a codemod rewrote (it parses nested
  template literals), `streamSse` refusing a walking URL once instead of retrying it, and a
  conventions rule against `fetch(`${ROLL_API}…`)` anywhere in `src/` (SECURITY, #2156).
- The entry every page loads had grown from 438 KiB by source (12-05, cd2aa1c349) to 451: the
  public header's account menu (#2049, mine) imported two key helpers from `components/ui.tsx`, and
  with them the whole module, `DotField`, the clipboard and `lib/time`. They're
  `components/menu-keys.ts` now, `Connecting` lives with its skeletons in `loading.tsx`, and a
  conventions rule keeps `ui.tsx` out of what the entry reaches: 436 KiB by source, 452 KiB in
  chunks (149 gzipped, from 156) (#2161). Measured by building both commits and diffing
  `tools/srctop.cjs` over `--sourcemap` builds.
- Read: code hosting's CI runner device login (#2151; the page names the login that's actually
  waiting, not the link's `for=`, and warns a runner gets secret values) and secrets' 75th review
  (#2147; a revealed value is text the toggle describes, read out by a screen reader). Nothing to
  change; the e2e rolld runs without secrets, so #2147 wasn't driven.
- A page-by-page pass against Linear and Vercel on the e2e's kept rolld (2026-12-08, every product
  with data, a change with reviews, a team-access preview). The project canvas showed one card of
  ten: everything added through the API, the CLI or an agent is stored at (0, 0), and the canvas drew
  cards where they're kept, nine under the tenth. Cards that cover an earlier one, or share a spot
  exactly, are drawn in the next free cell of the grid now (`untangle`, nothing saved), #2167.
  Opening a team-access preview as a signed-in person failed at once: the visit page writes as it
  opens, after a redirect, before the session's CSRF token is known. A page's first write waits for
  it now (`readyToWrite`), and `session-fetch.test.ts` checks `apiUrl`'s fetches again (it matched
  nothing after #2156), #2179. Past it, previews' router answers that person 404 for the visit
  (`Visible` on a POST route); with the previews thread.
- The e2e rolld left up after that drive spun for 21 hours at 3+ cores (6.9 GB over its unit's 6 GB
  `MemoryHigh`, the kernel reclaiming nonstop) and starved every thread's builds until the watchdog
  caught it. It's stopped at the end of each drive now.
- Tabs name what's open: "shop · roll", "Previews · shop · roll", "cache · Redis · roll",
  "assets · Storage · roll", "catalog · Search · roll", "clicks · Streams · roll". A bucket's route
  says it from its address; the rest set it once their data is in (`lib/use-title.ts`), held over
  the router's own title while the page is up (it writes it again whenever a loader settles: a
  deferred set lost to the project's Logs tab), and let go on leaving (#2183).
- Home's "Not in a project" listed 27 resources, almost all previews' copies of the project's
  databases and buckets. A branch whose parent (or its parent's) a project holds is counted, not
  listed ("16 of them are branches of your projects' resources"): 11 left (#2184).
- A resource's page keeps its project: "shop / Redis / cache" in the crumb, linked to its canvas
  (Redis, NoSQL, search, buckets; a service's did already), and the project's row lit in the
  sidebar on the page of anything it holds (#2186).
- The pull-request hints said "POST …/changes" (an API path in a person's hint): `roll push` or
  `git push` from any branch but the default one, named (#2188).
- Previews' copies of streams, queue vhosts and tasks tenants are their project's too: the previews
  list says whose copy each is, and an earlier push's carries the preview's name. Home's strays went
  from 11 to the 3 that really are (#2191). An idle e2e rolld with every product on held
  250–480 MiB over 8 minutes, not growing: the 6.9 GB of 12-08 built up over a long run with drives.
- Every page at 390 px, both schemes: nothing wider than the screen, but axe found controls with no
  name there (Home's New project, a repo's and a package's owner link, a bot's Shrink: their words
  hide on a phone) and Redis's and NoSQL's quickstart out of the keyboard's reach. A conventions rule
  now fails on a control whose only words hide under 640 px (#2192).
- Left as they are: the Account page's narrow column (a long settings form, as Vercel's and
  Linear's are; the full-width request was roll code's pages) and the tasks overview's AWS cost
  estimate (search shows the same panel: what roll costs to run, the operator's view, a product
  decision rather than polish).
- Phones, used rather than read (390 px, touch): a preview's sheet covers the screen there, so it's a
  modal dialog on a phone (focus in, back to its row), the non-modal peek on a desktop (#2195);
  targets are 24 px (a preview's service links, secrets' set-in-several button, which was also
  invisible without hover, its environment headers, a repo's crumb and file list, #2195 #2197).
- First loads, again, two days after #2161: every page's entry had grown from 436 to 534 KiB by
  source and Home from 745 to 895. The bots' teammate panel host was imported by the root route,
  bringing the workspace's every-product client through `org-scope` (a one-line `resourceKey`): it
  loads when a dashboard frame appears now, and the entry rule starts from the root (459 KiB,
  #2198). Home carried the ⌘K palette's contents and the automations' UI for one `cronText`: on
  demand, and in `cron-text.ts` (841 KiB, #2199). The bots' sidebar roster is on every dashboard
  page by its design and stays.
- A weight budget the merge gate checks (#2201): `pnpm --filter dashboard weight` builds with a
  manifest, sums the entry's and Home's first-load chunks, and fails over
  `apps/dashboard/weight-budget.json` (entry 500 KiB, Home 920; 476 and 879 at landing) with the
  largest chunks. Its own CI job, `dashboard-weight`. With #2198's root route put back it fails
  (552 KiB of 500).
- Answering a note on a phone works (the Reply box mid-screen, in reach); a preview sheet's service
  address is a 24 px target and its "open on a phone" code hides on a phone, where the link is the
  way (#2202).
- Read and nothing to change: roll CI's follow-up (an outside reporter's link http(s) only, why a
  log is incomplete), access's checkup saying when its scan looked (#2084), and the cut-off naming
  code tokens and machine links (#2093).

Looked at and fixed on 2026-12-02:
- Other threads' new pages this week (MCP gateway's project servers and prompts, access's "who
  can", apps' email targets, previews' notes, secrets' promote review) held against the scans. The
  "Who can…" box answered with a bare "Ask" while it waited and drew its error edge to edge; it
  says "Asking…" and pads the error like every panel (#1620).
- Toggles were drawn three ways (queues filled with the foreground, code review settings with the
  accent, preview settings with a hidden checkbox). They're one `Switch` in components/ui.tsx:
  `role="switch"`, the accent when on, a focus ring, reduced motion honoured (#1621). Destructive
  buttons were already one style outside the agents surface (a neutral trigger, then a solid red
  confirm).
- The conventions ratchet (#1617) caught its first slip in the merge queue: two 12 px icons in
  secrets' value reveal from #1618, made 14 px.
- The second look, after search's restore to a moment (#1559), access's guardrails (#1622) and
  time windows (#1634), and apps' Redis copy (#1606), on a rolld built from main (an older one
  drew "Invalid Date" in the restore dialog, its history fields missing):
  - The token builder's "Only between" drew a 12-hour clock in a box too narrow for its AM/PM, so
    18:00 read "06:00"; the week broke after Wednesday. The times fit and the days have a row.
  - Tab strips that scroll sideways (a search cluster's sixteen tabs at 1440 px cut "Performance"
    to "Perf") gave no sign of more. `.scroll-fade-x` in globals.css fades the edge that has
    more, and only that one, from the strip's own scroll position; 18 strips use it.
  - The OAuth clients field's placeholder listed four clients and was cut off; it adds one at a
    time, and says so.
- Two dialogs were drawn by hand: search's Restore to a moment and the "Confirm it's you" prompt
  (sudo mode). Neither held focus inside nor made the page behind inert, and they looked unlike
  the others. Both are the shared `Dialog` now (focus stays inside on Tab, Escape closes, the
  page blurs behind), and `reauth-dialog.test.tsx` covers the prompt's flow: a code confirms and
  the change runs again, Cancel leaves it refused. Access's waiting approvals and secrets' Notify
  me are anchored popovers (`role="dialog"` without `aria-modal`), as they should be.
- An apps service's Settings (14 sections, 8,400 px, a section list that follows the scroll, as
  Vercel's project settings are a list of sections) cut off 23 of its 55 field hints: "from..to=
  instances, one a line, a time zone after it (UTC if none)…" and the rest of the sentence was
  gone, with no tooltip. The shared `Field` (redis/shared.tsx, 19 files) lets a hint wrap now; no
  other product's settings had a cut hint, so only this page changes (210 px taller).
- Scripts each page downloads: see "Weight" (#1627, #1630). `conventions.test.ts` now also fails
  when a route's loader, head or skeleton imports a module outside a short list (it names the
  file, the line and the module).
- Today's pieces on a phone (390 px). The restore dialog, the token builder's hours and access's
  guardrails fit. An apps service's header cut "Deploy a folder" off its right edge; on a phone
  its other actions (Sleep, Restart, Pause, Wake, Resume, Run now) are their icons, each still
  named. The header's action strip, the token builder's rules table and apps' settings list fade
  where they run off. Four lines of apps' copy printed backticks round `roll up`; they're code.
- Every table and strip that scrolls sideways fades where it runs off: 54 more, and the 9 with a
  border scroll inside it, so the fade doesn't eat the frame. The fade shows only while
  something's cut, so wide screens are unchanged. Left plain: secrets' grid (its sticky Key
  column), code and diffs, and the agents and marketing surfaces. `conventions.test.ts` fails on a
  new unfaded one (#1661).
- Other threads' pages since the morning look. Access's daily quotas read well, and so does the
  MCP gateway's "Start from" catalogue. Previews' Subset field (#1623) dropped a line it couldn't
  read when the field lost focus ("public.users all" vanished, "* = ten" was taken in as NaN%). It
  keeps the text and says which lines aren't rules until every line reads (#1667).
- Secrets' Kubernetes clusters (#1654) take an allowlist of namespaces; one the pattern refuses
  (`Team-A`, `team_b`) left Add and Save greyed out with nothing to say why. The field names the
  ones it can't take and what a namespace is. The consent page's "can read values without asking
  you" caution (#1637) was in the accent, which reads as a status here; it's red, like the page's
  other "only if you meant to" line.
- Secrets after its UX batch, every view at 390 px. The link suggestions squeezed "on the canvas,
  not linked in Development, Staging, Production yet" to one word a line beside the buttons; it's
  a line of its own on a phone. A protected environment's empty state said "Writes here apply at
  once" under "Protected: writes open a change request", and "(1 approvals)" read for an
  environment saved with 0 (#1672).
- An empty state's commands (secrets' `Teach`: an environment with no secrets) ran off a phone's
  edge: `roll secrets set … KEY=valu`, and the install line's `| sh`. They wrap now, a wrapped
  command's rest indented under it so it never reads as the next command; copying still gives one
  command a line.
- A sweep of every main page at 390 and 1440 px (`review-1203/sweep.mjs`: page overflow, anything
  past the right edge, text cut with no tooltip, page errors) found no overflow. Text cut with no
  way to read it on a phone, where there's no hover: Home's "No computer connected yet: run roll
  agen…", the stat hints in queues, streams, Postgres and tasks, and a bucket's id line. They wrap
  on a phone and keep a tooltip above it (#1689).
- What each page downloads had crept back up as other threads' features landed: Home 424 → 433
  KiB, search 462 → 480. Two builds with source maps, compared by source over the chunks a page
  loads, put nearly all of it on one dialog: New project, which the shell mounts on every page,
  had gained a repository picker (about 28 KiB minified of picker, roll code's names and the
  queue client). It loads when it first opens or once the page is idle now
  (`workspace/new-project-open.tsx`), and `conventions.test.ts` fails on a static import of it.
  Home 420, secrets 531, search 461, apps 461, access 409 KiB: under the morning's (#1692).
- Light mode for this week's pieces (the scroll fades, the restore dialog, the namespace line,
  `Teach`'s wrapped commands, the token rules on a phone) reads as dark does.
- axe again, every page plus this week's (secrets' views, previews, members, a search cluster, an
  apps service and its settings), dark and light. The solid red buttons (Delete, Purge, a confirm's
  red verb) put white on `#ff3b30`, 3.5:1 in dark mode; they're on `--danger-fill` (light mode's
  red, 5:1) in both, and `conventions.test.ts` fails on white text on `bg-danger`. In light mode
  the sidebar's shaded project row (the one you're in, or under the pointer) drew its second lines
  at 4.4:1; they take the muted grey there.
- The agents canvas's "Canvas views" tablist held its "Other views" menu and New view button among
  the tabs (axe `aria-required-children`); the tablist is the tabs alone, the two sit just after it
  (#1699).
- The agents canvas's cards were `role="button"` round their own controls (axe
  `nested-interactive`): a screen reader read one button and might never reach the ones inside. A
  card that opens is a frame with a real button over it that opens it (`data-card-open`: the
  canvas's tab stop, arrows, Enter and its ring) and lets the pointer through to what's inside; one
  that doesn't is a labelled group (#1702).
- The keyboard on this week's new forms: all submit on Enter. Escape did nothing in secrets'
  Kubernetes add and edit forms or the access page's add-a-server form, where secrets' other inline
  forms close on it; now it closes them (#1703).
- Other threads' open pull requests, read for what they undo, is a check now:
  `node scripts/pr-reverts.mjs <number>` fails when a branch leaves a file as an older main had it
  or deletes a file someone just added, and lists the lines it deletes that others landed lately.
  #1690's broken head trips it on 79 files; every open pull request that day passed. AGENTS.md
  asks for it before a land (#1708).
- Secrets' leak alerts (#1658): Rotate on a leaked key, in Health, ran on one click, where a
  secret's own Rotate asks (the old value stops working); it asks now. Dismissed findings were drawn
  at 60% opacity, under AA; they keep full text, sorted last and marked by their dismissal (#1712).
- Every page downloaded the server-function client: the public repo pages defined their server
  functions in their route files, and a route module outside its component is in the entry. They
  live in `lib/repo-server.ts` now and loaders import them with `await import()`; a test fails on
  `createServerFn` in a route. 4 KiB a page (Home 416 KiB); seroval stays, the router's hydration
  needs it (#1717).
- The agents client every page needs built the model gateway's relay API from `agents-gateway.ts`,
  whose other 650 lines (settings presets, checks, usage maths) serve only the gateway's screens:
  the 19-line factory has a module of its own now (`agents-gateway-api.ts`). Home 418 KiB (#1722).
- The motion library rode on every page (126 KiB minified, second only to React): the agents
  popup's frame lived in the header button, and the shared Dialog, which the shell mounts, imported
  its title crossfade and its height glides from one module. The frame loads with the surface, the
  crossfade with the first dialog that opens, and the glides never needed motion (the browser's
  own animations). 41 KiB less on every page: Home 425 → 383 KiB, storage 412 → 370. A test walks
  the shell's static imports and names the path if motion comes back (#1733).
- Other threads' pages since the morning look (apps' audit log, SSH keys and notifications,
  secrets' time-boxed elevation, access's step-up on approvals, the MCP gateway's hooks,
  constraints and poisoning scan), on a rolld built from them: the sweep at 390 and 1440 px and axe
  in both themes found nothing new. A project's notification targets offered 44 events as one
  run of checkboxes; they're in nine groups now (Deploys, Alerts, Errors, Instances, Jobs and
  uptime, Domains, Data, Spend, Security and access), each heading ticking or clearing its group,
  and an event no group lists yet shows under Other (#1747).
- What the dashboard's own server answers with, against Vercel's and Linear's: only `/oauth/`
  refused framing, so any site could overlay an approval's Allow, a token's Revoke or a secret's
  reveal in an invisible iframe and steal a click (shown: a page on another origin rendered
  `/dashboard/access` inside its frame). Every answer now says `frame-ancestors 'none'` and
  `X-Frame-Options: DENY` (the same page is refused), `nosniff`, and a referrer policy that keeps
  a page's path from the sites it links to (#1752).
- A full Content-Security-Policy, reported but not enforced yet: scripts only with a nonce made per
  request (TanStack puts it on its inline scripts through the router's `ssr.nonce`, and
  'strict-dynamic' lets what they load run), `connect-src` this origin, rolld's API and the product
  endpoints it hands out next to it, `object-src 'none'`, `base-uri` and `form-action 'self'`. Every
  main page, the agents popup and New project, dark and light: no violation, and with the policy
  enforced through a proxy every page rendered (#1784).
- Search's cost that follows use (#1604): its usage table, the cluster's Usage tab and the spend
  cap read well and pass the sweep and axe. The same tiny cost read "$0.0000" in the list (free)
  and "<$0.0001" on the cluster's page; the shared `formatUsd` says "<$0.0001" for anything under
  four places now, everywhere. The cluster list's id line wraps on a phone, and the cluster's
  Quickstart `<pre>`, which scrolls sideways, takes focus so a keyboard can scroll it (#1786).
- The access client was on every page for the shell's waiting approvals and elevations: a bundle
  keeps a module whole, so their seven calls brought all 27 KiB of `access-api.ts`. They're
  `access-approvals.ts` now (re-exported from `access-api`), and Home's "Connect an agent" loads its
  choices with the client on the first hover or open. Every page is 25 KiB minified lighter (10
  gzipped), Home 33 (12); the shell-imports test covers Home too and names the access client.
- The apps client was on every page too, for the services and usage the sidebar, Home and the
  canvas list (`workspace-resources.ts`) and the link a staged card makes on Deploy: those three
  calls and the cards' labels are `apps-services.ts` now (re-exported from `apps-api`, and still in
  `appsApi`). 22 KiB minified less on every page (7 gzipped); the shell-imports test names the apps
  client as well.
- `workspace-resources.ts` lists every product's resources for the sidebar, Home and the canvas,
  so it brought storage's, NoSQL's, Redis's and the MCP gateway's clients whole for a list, a
  create and a usage each. Those calls are `storage-buckets.ts`, `nosql-databases.ts`,
  `redis-databases.ts` and `mcp-upstreams.ts` (re-exported, and still in each client's object).
  33 KiB minified less on every page (11 gzipped): since the morning, 839 → 759 KiB on every page
  and 958 → 870 on Home. The shell-imports test reads the clients from one list, `WHOLE_CLIENTS`.
- The sidebar carried a project's whole elevation panel (its request sheet and policy form) for
  two small notes, and the shell the whole accounts client for who's signed in and the re-auth
  dialog. The notes are `elevation-notes.tsx`; the session store, `useSession` and signing out are
  `accounts-session.ts`; the re-auth dialog loads the client when a change first asks for a proof.
  20 KiB minified less on every page (7 gzipped): 739 KiB on every page, 850 on Home. The list is
  `SHELL_PARTS_ONLY` now (it holds the elevation panel too).
- The Content-Security-Policy is enforced (it was reported since #1784; `ROLL_DASHBOARD_CSP=report-only`
  steps back, read per request), with `frame-ancestors 'none'` in it. Previews' session replays
  were the one thing it would have broken: their frame loaded the preview's stylesheets and fonts
  by URL. Since #1797 a replay carries its styles and fonts inline, and a note's replay plays
  styled under the enforced policy (a recording stubbed in the browser: its `<style>` rules, a
  `data:` font, an `https:` picture). The 26 page runs, the extra pages (Redis's data browser,
  OAuth consent, sign-in, shares, a blob, the previews tab) and the replay showed no violation
  against the server enforcing it. The player's own `<base>` is refused by `base-uri 'self'`
  (one console line per replay; the player makes every URL absolute itself, so nothing changes).
- The end-of-phase look (2026-12-04, a rolld from main at #1788 with today's access, MCP gateway,
  previews and secrets UI): the sweep at 390 and 1440 px and axe in both themes over 30 pages found
  nothing new. The MCP connect panel gave Claude Code all 680 tools (~93k tokens of an agent's
  context) by default, against what the user asked for on 2026-11-30 ("we need search tools"); the
  MCP thread is making every client start in search mode (feat/mcp-connect-search). A test now
  runs start.ts's middleware: every answer refuses framing, a page holds to its enforced policy.
- Every tab kept a core busy for nothing: the Horizon mark queued its next frame whatever it
  showed, so each one on a page (the sidebar's, Home's prompt) redrew 60 times a second forever,
  solid, still and offscreen; DotField did the same behind heroes and empty states, and a chart
  that isn't live (queue depth, connections) after it had eased to its data. They stop once
  still now and wake on what changes them (a state, the pointer near, a click, new samples, a
  resize, a theme switch), and the mark and the field wait offscreen (#1814). Main-thread time
  over 10 s at rest: Home 966 → 6 ms, storage 581 → 25, a project 1,048 → 34, tasks 1,471 → 138,
  queues 3,009 → 1,157 (its live rates chart pulses its newest point on purpose). The globe
  (`RollMark`) keeps breathing at rest, by design, and already waits offscreen.
- With #1810 and previews' #1812 on main, a note's replay plays styled under the enforced policy
  with nothing in the console.
- Loading Home was 21 React commits and 5,600 component renders (counted through the devtools
  hook on an unminified build, `review-1204/commits.mjs`). Two causes were ours: the shell read the
  marks' state to hand it to a 15 px logo, so each "thinking" hold and release re-rendered the whole
  shell, and every `useMarkBusy` read the same context; and each placed resource's spend set the
  store on its own, eight renders of Home for eight resources. The state and the actions are two
  contexts now and only `MarkLogo`/`MarkHorizon` read the state; spend that arrives within 50 ms
  is shown together. 15 commits and 3,700-3,900 renders. Left: TanStack's `Link`s re-render on
  the router's own state changes during load, and the canvas re-renders whole as its cards' data
  arrives.
- The project canvas re-rendered whole (about 500 components) on every agents event, for the
  Agents button's dot, and the sidebar's project list did too, for each row's "agents working";
  both read the agents' context where only a dot and a line show it. Those are components of
  their own now (`AgentsWorking`, `ProjectRowLine`), and `useMarkActions` lets the twenty
  components that only drive the marks (Ask, consoles, deploys) stop re-rendering when the marks
  change. The header's roll.toml drift listed the project's services a second time and read
  everything again each time the canvas's inventory grew; it takes the services the page already
  polls and reads again only when the repos, names or databases it compares change. The canvas
  re-renders whole twice after mounting, not five times, and asks for its services once.
- The agents canvas looked for the prompt bar every frame until it mounted, and it mounts only
  once a machine is connected: with none (everyone before `roll agent up`), an open popup ran a
  frame loop for as long as it was open, 578 callbacks and 838 ms of main-thread time every 10 s.
  It looks four times a second now: 21 ms, and the demo's canvas still keeps clear of its bar.
- Every page's start built two Intl formatters it didn't need: the month's name (`monthOf`, asked
  on every render of the sidebar, Home and the canvas, `toLocaleString` with options each time)
  and search's counts and the spend lines (`toLocaleString("en-US")`). The first one loads the
  locale's data: 89-139 ms of one long task at 4× CPU slowdown on storage, a search cluster and a
  service. The month comes from a list once a day now, and the numbers through `groupDigits`
  (`lib/digits.ts`, the same output); neither shows in those pages' profiles.
- What a page does to start, closed: at rest nothing draws; Home and the canvas render less
  while they load; no formatter is built to start. The agents popup's first open mounts 142
  components (one long task, about 120 ms on a laptop, most of it evaluating its code and the
  first layout), so mounting less wouldn't buy anything. React's own work on a product page (about
  400 ms at 4×, 15-20 commits) is what a page of that size costs.
- The project canvas spent 500 ms of its start (at 4× slowdown) drawing its dot field dot by dot:
  a card that only appeared as the page loaded (the secrets card once the project's secrets were
  read) counted as one that had just arrived, and an arrival's ripple lifts every dot for 2.5 s. A
  card ripples now only when it's staged or was placed in the last 10 s (`addedAt`); the field
  draws from its pattern while the page loads (36 ms). What's left is the first layout, read a
  little early by `fit`.
- The fresh look at other threads' work on main since the morning (a rolld from main at 16:00 UTC):
  the sweep at 390 and 1440 px and axe in both themes over 30 pages found nothing new; the MCP
  connect panel now starts in search mode (23 tools, ~3,900 tokens). The secrets page's link
  suggestions were a box of rows with no name above an empty state ("No secrets in shop yet"),
  read as the page's first thing; they're a section headed "Link what's on the canvas" with a
  count now. (The sweep's two "clipped" fields on a service's settings are `sr-only` checkboxes.)
- A secrets change request driven from asking to applying (`review-1204/change-request.mjs`):
  Production said "Protected: writes open a change request (1 approval)" and its empty state
  "Writes here open a change request", while the write went straight in. Since #688 a new
  project's production is protected with `approvals: 0`, and whoever may write there writes at
  once; the dashboard still counted 0 as 1 (`Math.max(1, …)`). It says so now ("checks, sandboxes
  and previews never reach it; writes apply at once"), and the protect switch's tooltip follows
  the environment's own approvals. With one approval asked for: the offer said "Production is
  protected. production is protected: open a change request." (the server's reason repeating the
  heading; a folder gate's reason, which names its approvers, still shows); a request's added key
  read "now ••••••••", a hidden value that isn't there ("not set" now, in Compare too); and a
  request an admin applied without its approvals read like any applied one ("without approval"
  now, the reason being in the audit log).
- An MCP upstream's recorded calls and sensitive-data masking, driven (`review-1204/mcp-record.mjs`,
  `mcp-read.mjs`; a fake upstream answering with a card number, a rolld on a fresh home with
  `ROLL_SECRET_KEY`): added, pinned, Card numbers masked, recording on, `tracker__search` called
  through `/v1/mcp`. The agent read `[card ••••4242]`, and the record reads well (what was sent with
  credentials taken out, the answer, its audit row). Two things went to the MCP thread rather than
  into the dashboard: a record's row can't say it carried sensitive data (the list has no counts;
  opening one is an audited reveal), and a pinned server's Review tab holds its limits, hook and
  masking above the tools it's for. Without `ROLL_SECRET_KEY`, adding a server says so plainly.
- Apps' MySQL (#1800) is a template, and the canvas offered templates only while it was empty: a
  project with anything on it had no way to MySQL from Add (typing "mysql" said "Nothing
  matches"), where Railway's New lists its databases whatever the canvas holds. The Add menu offers
  the templates in both places now, and a database one (MySQL, `database: true` in
  `lib/templates.ts`) among Databases and storage, opening its deploy page. That page said "What it
  asks is asked below" over a template that asks nothing; it says it asks below if it needs
  anything. Driven to the plan, not applied (it pulls MySQL's image).
- The change request again at 390 px (`WIDTH=390` on `change-request.mjs`): the offer's message
  field shared its row with the two buttons and showed "added PH"; on a phone it takes the row now
  and the buttons go under it. The request, its "not set", and the bypass dialog read well there.

Looked at and fixed in the 2026-12-01 review (done inline from the screenshots in
`~/.cache/roll-polish/review-1201/`; two reviewer subagents stalled):
- Settings saved three ways: Redis and storage end each section with a bar (whether anything's
  unsaved, Reset, Save on the right), a repo's settings had a bare Save under its fields. The bar
  is one component now, `SaveBar` in components/ui.tsx (it was storage's), and a repo's General and
  Landing sections use it.
- Secrets' link suggestions wrapped freely: a resource with five keys pushed "Link in all 3" onto a
  second line. Each row keeps its actions on the right now. At the top folder, the folder path was a
  lone "/" that read as a stray character; it's drawn only inside a folder (#1596).
- A project's Members table had uppercase, letter-spaced column headings; every other table's are
  sentence case, as `th` in queues/ui.tsx sets them.
- The "New …" flows side by side: Code's inline form opened with "New repository", Redis's,
  NoSQL's, storage's and search's with a bare name field. They open with "New database", "New
  bucket" or "New cluster" now. Also: a change's "no checks" was at the panel title's size; storage's
  IAM and API headers printed the account id twice; the Branches tabs stretched an empty list to the
  New branch panel's height (#1613). Empty Create buttons stay disabled until there's a name, as
  Linear's do.
- A project's Logs and Metrics with no services had no heading and their card pinned to the top
  left; they use the project tabs' layout (Members, Previews): the tab's name, a centred column.

Looked at and fixed in the 2026-11-30 evening review (a fresh reviewer; shots in
`~/.cache/roll-polish/review-1130b/`):
- Light mode: the sidebar's current page and every hover were white on white (`bg-white/[…]`, 70
  uses in 22 files); they're `bg-fg/[…]` now (#1527).
- Segmented labels wrapped ("Claude Code" on two lines), and command blocks cut off under their
  copy button; labels stay on one line and commands wrap. Side-by-side panels stretched to one
  height left 200–430 px of blank; they size to their content (#1528).
- Framed pages' titles used four sizes; they use the dashboard's one (#1529).
- Redis's card said "Idle" where every other card and its own page say "scaled to zero"; its
  Clients figure said "async durability"; the queues' Stored line printed a server path; the
  default vhost was a lone "/" (#1530).
- Word figures ("scaled to zero") were 20 px semibold mono; they're in the UI face. A project's
  icon letters showed capitals but saved as typed (#1531).
- Home listed each project's spend twice (its card and the month panel) (#1532).
- MCP and access's token policy was a run-on sentence of nine controls; it's a titled panel, one
  setting a row, that says "Saved" (#1538).
- 142 lucide icons were 12 px; they're 14 px (#1541).

Looked at and left: "View on roll.sh" in roll code (the rule covers the logo, lockups and titles;
this names where the link goes). A bucket's name in mono (an identifier). Pages outside the frame
(sign-in, consent, shares) keep their own title sizes.

Looked at and fixed in the 2026-11-30 review (the pages the earlier sweeps skipped: Deploy,
Invites, Testers, agents' Connect and Shares, a token's page, queues' tabs, code's owner and repo
pages, storage's sign-in, streams; dark and light):
- Deploy and Invites drew with no sidebar or header; both are in the frame now, and the framed
  pages leave their padding to it (#1463).
- With roll apps or the edge on, a path rolld doesn't serve answered a bare 404 without CORS, which
  the dashboard read as "Can't reach rolld" (with the offline line). rolld's API now has a 404
  fallback of its own that later router merges keep (#1462).
- Sixteen rows and cells that open, select or expand on a click took no keyboard: Postgres
  databases, stream topics, queues' users, connections and exchanges, the tasks lists and
  schedules, an app's deployments, the NoSQL, search cluster, Discover and index browser tables,
  and Redis's long values. They take Tab now, Enter or Space does what the click does, and the
  focus ring is drawn inside the row (`pressable` in components/ui.tsx). `scripts/click-only.mjs`
  lists every element with an `onClick` and no role, tabIndex or key handler. What it still lists
  is on purpose: the canvas's cards, the drawer's backdrop, the marketing pieces, wrappers that
  stop a click reaching the row, and tasks' error line, which a click dismisses.

- How long ago: seven functions said it seven ways ("12s ago" and "0s ago", "just now", "400d ago",
  "1y ago", a date after 60 days). `lib/time.ts`'s `ago` is the one way now ("just now", then m, h,
  d, mo, y), and the others call it (#1466). The agents surface keeps T3's "5 min ago".

- The project's Add menu, a command menu (type to filter, Enter takes the first match), took no
  arrows, and Escape dropped focus on the page. Arrows now walk the search and the options (down
  into the list, up back to the search), and Escape gives focus back to Add.
- The account menu and roll code's ref picker took no arrows either, and Escape inside them, or
  inside secrets' Notify me, dropped focus on the page. Up or Down on their button opens them, the
  arrows walk their items, and Escape gives focus back to the button. The pieces are shared in
  components/ui.tsx: `useDismiss` (a press outside or Escape closes; Escape from inside hands focus
  back) and `walkArrows`. Previews' Branch button opens a form, not a menu: Tab is right there.

- Twenty-six "Are you sure?" questions (deleting a queue, a topic, a branch, a vhost; purging,
  revoking, force-closing) were the browser's own `confirm()` box: grey, unstyled, the site's
  address as its title, and in Chrome a "prevent this page from creating more dialogs" box. They're
  roll's dialog now (`confirmAction` in components/confirm-dialog.tsx, drawn by `ConfirmHost` in
  the frame): the question as the title, the rest as the lead, the button named by its verb and red
  when it removes something, and focus on Cancel then, so Enter can't delete. Nothing in the
  dashboard calls `confirm()` any more.
- An app's per-minute metrics table had its figures left-aligned under left-aligned headings; they
  line up by place on the right now, as the service's other tables do.

- Names, keys, URLs and ids cut off with an ellipsis had no way to read them whole: 155 places
  (`truncate` around a string with no `title`) show the full value on hover now. Measured on the
  main pages: what's clipped with no tooltip is down to 3 at 1440 px (connection strings, which
  copy whole) and 14 at 390 px (most of them the stat figures' sub-lines; Next).
  `~/.cache/roll-polish/review-1130/truncscan.mjs` finds them; `overflow.mjs` measures the page.

Looked at and left: agents' Connect and Shares put an icon before the heading; that's the agents
surface's own system (docs/code/agents-design.md). Testers, seen by someone who isn't an admin,
puts its heading inside the empty panel, like Account signed out.

Looked at and fixed: two pages reached from chat messages, Chat identities and an alert's
Acknowledge link, drew with no sidebar or header. Both are in the frame now. The alert page reads
with the skeleton, fails with `LoadFailed` and Try again, and keeps the alert on screen when an
acknowledge fails (#1455).

Looked at and settled: the slow-link weight, re-measured quiet (see "Weight"): 4.1 s.

Looked at and fixed in a review of every page at 1440 px against Linear and Vercel (2026-11-29,
contact sheets held and loaded): the header's crumb was lowercase on every product page ("redis",
"storage", "queues / vhosts") and capitalised everywhere else, and each contradicted its own page
heading; crumbs now say what the heading says. A project's Logs and Metrics with no services were a
grey line (and, on Metrics, environment pickers and "Add charts" over nothing); both now say what
will show there and offer Add a service, which opens the canvas's Add menu (`?add=service`).

Looked at and left: where a deploy's reload lands. After G C on a tab whose build was replaced,
the URL is already the destination when the chunk fails (the router commits it first), so the
reload opens Code, a second reload (TanStack's own) opens it again, then the error page shows.
Logged per load, 2026-11-29.

Looked at and fixed at first run (a fresh rolld with nothing made, every list page, desktop and
phone): every product page already has an empty state with a first action. The account page,
signed out, was one grey line with nothing to press; it now says what it's for and offers Sign in,
back to the account after (#1396).

Looked at and fixed at tablet width (820 px and 1024 px, every page): the project's header cut off
Add and the gear. The six project tabs and the header's buttons only fit side by side from 1280
px, so the tabs are one select below `xl` (it was `md`). "Find a key" wrapped onto two lines; it's
an icon below `xl` now, kept on one line.

Looked at and fixed at phone width (390 px, every page, dark): MCP and access → New token opened
scrolled to its Name field, its `autoFocus` hid the heading and "What it may do" (at 1280 px too).
It now focuses with `preventScroll`. The queues overview's hero broke one word a line beside the
globe, which a `hidden` class couldn't hide (the mark's inline `display: block` won). It's now
wrapped, with phone-sized type.

Looked at and passed: light mode for this round's pieces (the unreachable line, `LoadFailed`, the
skeleton shapes, the keys list) reads well with the existing tokens. The pass found one wording
problem: the unreachable line said "showing what was last loaded" on a page that never loaded.


Looked at and left: the agents surface's first load. "Connecting…" under the thinking mark is
its design system's full-window state (docs/code/agents-design.md). It honours the loading rules,
and the canvas's layout isn't known until its data arrives, so a skeleton would only guess.

## One look for a repository's lists

Issues, pull requests, CI, the queue, commits and branches share `components/repo/list-look.ts`: a faint bar
names a group, a row is one line without a box, and colour is only for what it says (a state, a label, a
failure). What a row can do besides opening shows on hover, and always on touch. An opened thing's top row is
one line too: its mark, its name, where it answers and how it does. A page has one white button at most.

A repository has no Search tab: `/`, `t`, ⌘K on its public pages and the header's Search open one box over the
page (`components/repo/search-box.tsx`). It finds files by name and lines of code as they're typed, and leads
to the same words in commits, pull requests and issues. `/search` is where "Every match in the code" goes, with
upper and lower case, patterns and folders to narrow by.

## A public page over the dashboard

A profile, an organisation, a repository or a package has one address for everyone. A visitor sees it under
the public header. Someone signed in sees the same page as a sheet over the dashboard (`components/sheet/`):
it slides up from the page they were on, and "Back", Esc or the browser's own back slides it down to that
page. Beside it the sidebar is slim and opens over the page while the pointer or the keyboard is in it; the
button in it and ⌘B keep it open, and the browser remembers that. Everywhere else in the dashboard the sidebar
is whole.

Visitors never load the sidebar: `components/sheet/frame.ts` fetches it only for a browser with a session,
before the page is drawn, so nothing jumps.
