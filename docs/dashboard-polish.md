# Dashboard polish

The user's notes on the dashboard (2026-11-28): the loading "sometimes just appears", the project
page "could be more clean", and the New agent popup "can look better". This file holds how each is
done now, so other pages follow the same rules, and a ranked `## Next` list of what's still to do.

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

### The system (`apps/dashboard/src/components/loading.tsx`)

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

## The project page

- **An empty project** shows one list of what it can run (`workspace/add-list.tsx`, Railway's
  "What can we help with?"):
  - search;
  - "Deploy your code": a service, or a template;
  - "Databases and storage";
  - "Secrets and variables", with its three environments.

  A folder dropped below the list deploys it. "Add" in the header opens the same list as a menu,
  which also offers resources that are in no project yet.
- **The project's views** are one set of tabs (`workspace/project-tabs.tsx`): Canvas, Secrets,
  Previews, Logs, Metrics and Members. They show the same on the canvas and on the secrets page,
  so secrets are always one click away. Below `md` they're one native select, so the header's
  buttons stay in reach on a phone.
- **The header** holds those tabs, an icon to show previews on the canvas, Agents, Add and the
  settings gear. It no longer has a separate Secrets button or a second "Previews" button.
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

## Next

Ranked; the top item is in progress.

1. **Product detail pages**: replace the remaining tab-level "Loading…" lines with `Loaded` and
   skeletons, page by page as each product's thread touches them:
   - redis, nosql and search databases;
   - storage buckets;
   - apps services;
   - code repos.
2. **The canvas prompt bar and the thread composer** after the launcher's pass: check that
   they line up with the launcher's footer control style on real threads.
