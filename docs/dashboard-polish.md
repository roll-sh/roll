# Dashboard polish

The user's notes on the dashboard (2026-11-28): the loading "sometimes just appears", the project
page "could be more clean", and the New agent popup "can look better". This file holds how each is
done now, so other pages follow the same rules, and a ranked `## The project page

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
  so secrets are always one click away.
- **The header** holds those tabs, an icon to show previews on the canvas, Agents, Add and the
  settings gear. It no longer has a separate Secrets button or a second "Previews" button.
- **No footer strip.** Its counts and spend repeated the sidebar.
- **The sidebar's usage card** is two lines: the month, its spend and the projection, then the
  month's meter.

## Next

Ranked; the top item is in progress.

1. **The Horizon mark before hydration**: it's a canvas, so it's blank until the client's
   JavaScript runs. Render the static mark (`horizonSvg`) under the canvas until its first frame.
2. **The project header on a phone**: the six tabs push Agents and Add out of sight. Below `md`,
   collapse the tabs into a menu showing the current view.
3. **Product detail pages**: replace the remaining tab-level "Loading…" lines with `Loaded` and
   skeletons, page by page as each product's thread touches them:
   - redis, nosql and search databases;
   - storage buckets;
   - apps services;
   - code repos.
4. **The canvas prompt bar and the thread composer** after the launcher's pass: check that
   they line up with the launcher's footer control style on real threads.
