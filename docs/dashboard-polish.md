# Dashboard polish

The user's notes on the dashboard (2026-11-28): the loading "sometimes just appears", the project
page "could be more clean", and the New agent popup "can look better". This file holds how each is
done now, so other pages follow the same rules, and a ranked `## Next

Ranked by what a person notices first. The top item is in progress.

1. **Page-shaped skeletons.** The list pages (Redis, NoSQL, search) load as stat tiles and a list.
   Their database pages load as a heading, tabs, tiles and two panels. The shared `Connecting`
   still draws a single list, so content shifts when it arrives (see the contact sheets of
   2026-11-28). Add `SkeletonPage` shapes (list page, detail page) and use them in `Connecting`
   and the routes' `*Loading` placeholders.
2. **The last pages with their own placeholder text:** streams ("Connecting to rolld…"), queues
   (overview and list), tasks and Postgres databases. The account page is blank until it loads.
3. **Prefetch for the rest:** storage (its own `storageCall`), queues, tasks, streams and the
   secrets page's first reads.
4. **Product detail tabs:** the remaining tab-level "Loading…" lines, page by page as each
   product's thread touches them.
5. **The canvas prompt bar and the thread composer:** check that they line up with the
   launcher's footer control style on real threads.
