# Workspace projects

Workspace projects group existing product resources so the dashboard can show them together, and
remember where each one sits on a canvas. A project only points at resources: taking one out never
deletes it, and a project that's still home to any isn't deleted.

- Code: `crates/roll-workspace` (the store and the router), mounted by `crates/rolld/src/workspace.rs`.
- Client: `apps/dashboard/src/lib/workspace-api.ts`. Change it and this contract together.
- Tests: `crates/roll-workspace/tests/api.rs` (the router in process, on SQLite).

People share a project as its members, each with a role ([members.md](members.md): v1, workspace
and secrets). The routes are below ([Members](#members)).

## Where it runs

Workspace projects are always on: they are not a product in `ROLL_PRODUCTS`. The routes take the
operator token or any signed-in user's session (docs/accounts.md).

## Owners and members

Every project has a namespace (the `owner` column): the signed-in user who made it (their `usr_…`
id), or empty for one made with the operator token. Its maker is also its first member, as `owner`
(docs/members.md).

- A user who isn't an admin lists and reads only the projects they're a **member** of. Any other
  project is a 404. What they may change there is their role's: rolld's gate decides every route
  from their session's grant (docs/members.md, "Evaluation").
- The operator and admins see every project (D9).
- Names are unique per namespace, and a resource's place is per namespace: two people can each put
  the same resource on their own project's canvas. A shared project's canvas is one canvas.
- A project lists the caller's `role` in it when they're a member.
- A project can also be an **org's** (`owner` is its `org_…`, docs/orgs.md): made there with
  `org` or moved in with `transfer`. It has no owner of its own: the org's owners and admins are
  its admins, its members get the org's base project role, and roles anyone is given on it add up.

### What a canvas stands for

Anyone may put any resource on their own canvas, so being on a canvas proves nothing about who owns
the resource. Before anything acts on a resource through a project, it asks
`Workspace::trusts(project, kind, ref)`. Examples:
- a secret linked to a database's credentials;
- an audit sink writing to a bucket;
- a repo's checks and previews getting the project's secrets.

The answer:
- **The operator's projects** stand for everything on their canvas.
- **A person's projects** stand only for:
  - what was made through the project, or set to it: the resource's **home** (`homes`, D6). A
    create the evaluator places with `X-Roll-Project` sets it; `PUT …/homes/{kind}/{ref}` moves it.
    Only kinds whose ids are never given out again have one (`HOME_KINDS`: postgres, redis,
    stream, nosql, search, service, mcp_upstream, sqlite, mysql); a product deleting the resource drops it
    (`Workspace::forget_resource`). A person homes or places only what `Owners` says is theirs, and nobody
    anything of a product that isn't released and is off on this node (`Workspace::not_yet`), or that only
    roll's admins have yet (`Workspace::trial`: a member isn't shown an admin's card of it either);
  - what `Owners` (set by rolld) says is one of the project's **owners'** (role `owner`):
    - for the person who made the project, as before members: everything, when they're an admin
      account (`Owners::trusts`); for another owner, only what's their own (`Owners::owns`);
    - a repo under the owner's roll code owner (`ada/…`);
    - a search cluster the owner owns;
    - nothing else, until a product says who owns its resources.

Adding a member never widens this; adding an owner can, which is why only owners make owners.

A failed lookup is a no. Never decide from canvas membership alone: roll secrets' links and sinks,
roll code's secret lookups and roll previews all ask `trusts`.

- On a single node, the data is SQLite at `<home>/workspace.db`.
- With the system database (`ROLL_SYSTEM_DATABASE`), the data is Postgres, in the schema `workspace`.
  Nodes share it without leases, because every read-then-write is one `code_sql` write transaction.

### A person's own space and their orgs

A person's projects (namespace their `usr_…`) are their own space; an org's are the org's. A bot
puts what it makes in the space its turn works in (the subject's, the chat's chosen place, or a
personal bot's person's own) and asks its person, with a card, before making anything on the other
side (docs/code/bots.md §4.5): a canvas or a grant proves nothing about which side a resource
belongs to, so nothing moves across without the person's yes. A person's `profile` project holds
the secrets of their own profile (docs/secrets.md, "Secrets"; docs/code/bots.md §7.9).

### Making and looking on the canvas

Add (`components/workspace/add/`: the header's button, `A`, a card's "+", a double-click or a right
click on open canvas, or a file or an address dropped or pasted) makes most things at once from one
field, and their card says how that goes. What asks for more first is made in a popup in the middle
of the canvas (`make-popup.tsx`): a repository from another host, a service with all its options, an
MCP server roll can't sign in to by itself, and a resource that wasn't made, with its name. It's as
tall as what it asks and eases as its steps change. Escape goes back a step, then closes. The lists
in it are made of the same header, search, row and foot (`pick-row.tsx`): a row is one line with one
quiet note, and what a click does is said only on the row under the pointer.

What's there already opens as its page over the canvas (`components/resource/`), the project's
secrets too.

### Repositories

A repository is part of its project, like a database: the dashboard has no page where one is made
on its own. New project asks only for a name, what to start with and whose it is; "App" there
opens the new canvas's Add, which has the repositories. Add and the popup for a repository from
another host (`components/workspace/repo-picker.tsx`) share one way of making the pick real
(`lib/project-repos.ts`): a repository roll code already has is placed as it is; one roll's GitHub
App can see is connected first (roll code imports and mirrors it); a new one is made empty. A
project takes as many as it has. `/dashboard/code` only shows every repository as a card with its
project (and puts a loose one in a project); a repository's own pages lead back to the project in
their crumb. A repository's first page (`components/code/repo-overview.tsx`) is what's in it: the
files at the default branch's head and the README, with what it is and its latest landings beside
them; an empty one says how to push the first commit. Cloning and connecting an agent are buttons
in its header. roll code's pages take the content panel's whole width, as every page in `AppShell` does, so a file
list, a README or a diff has the room; past 2000 px the README sits beside the files.
A repository's Settings tab is a menu of sections with one section's sheets beside it
(`components/code/repo-settings.tsx`; the open one is in the hash, `#settings/landing`). A change's
page is its diff and reviews, with one rail for what decides whether it lands (blockers, checks,
review, preview). Their panels are `Sheet` and `Part` in `components/code/shared.tsx`.

### Shortcuts

A person's own view (personal, in the dashboard's context switcher) can hold shortcuts to what
lives in their orgs, so they manage everything from one place: an org whole (`org`: every project
of it they reach, new ones too), a project, or a resource on one of an org's projects
(`crates/roll-workspace/src/shortcuts.rs`). A shortcut is only where to look:

- **It never decides anything.** Ownership, billing and permissions stay the org's: everything done
  to the project or resource itself is decided as it would be without the shortcut, on every
  request.
- **Read back only while it's reached.** `GET /v1/workspace/shortcuts` answers a shortcut only
  while the person reaches the project it is or is on (their own membership, a group's or the
  org's role, now), and only while that project is in an org; a base role of `none` hides them
  until it's raised again. An org's own is answered while they're in it. Each comes with the org it lives in now.
- **Leaving drops them.** Leaving an org, being removed from it, or a linked group taking them out
  deletes their shortcuts to what's in it, in the same write; joining again doesn't bring them
  back. A project moved out of an org takes its other members' shortcuts to it, and a deleted
  account takes all of its own.
- **The person's own.** Only a signed-in person's session reads or changes them, never a token
  (403), as with their invites. At most 100 a person (409 `limit`).

The sidebar lists every project the person reaches, wherever they are: the context's first, then the
rest, each with its org's picture and name, in the order the person drags them into
(`lib/project-list.ts`; docs/code/agents-design.md, "Projects"). Nothing is hidden and nothing is
picked in a menu. Resources pinned from an org's canvas are under "From your organisations"
(`components/workspace/shortcuts.tsx`, `lib/shortcuts.ts`), pinned from a resource's "…" menu or its
sheet's More. The API's `org` and `project` shortcuts have no control in the dashboard: everything
they would show already shows. Opening an org's project keeps the person where they are. Their own
Home counts every one of these: what runs in them and costs, and what in them is failing, waits on
the person or has a secret to fix; an org's Home has the org's alone. `/dashboard/code` lists every repository they
reach. The month's spend on Home is of what Home lists, so its projects, its products and what's in no
project each add up to it (`lib/home-money.ts`). Where not all of it is the person's own to pay, it
says who pays what.

## Tables

```sql
projects(id TEXT PRIMARY KEY, owner TEXT NOT NULL DEFAULT '', name TEXT NOT NULL,
         description TEXT NOT NULL DEFAULT '', icon TEXT,  -- icon: checked JSON, see Shapes
         created_at INTEGER NOT NULL, secrets_x REAL, secrets_y REAL,  -- the Secrets card's place
         UNIQUE (owner, name))
resources(owner TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL, ref TEXT NOT NULL,
          project_id TEXT NOT NULL, x REAL NOT NULL, y REAL NOT NULL, added_at INTEGER NOT NULL,
          PRIMARY KEY (owner, kind, ref))
members(project_id, user_id, role, environments,  -- JSON array, or NULL for the default
        added_by, added_at, PRIMARY KEY (project_id, user_id))
project_invites(id, project_id, token_hash UNIQUE, email, role, environments,
        state,                                      -- pending | used | revoked
        created_by, created_at, expires_at, used_by, used_at)
homes(kind, ref, project_id, set_by, set_at, PRIMARY KEY (kind, ref))
member_events(id, at, action, project_id, actor, subject, detail, ip, claimed_at, done)
groups(id, name, description, source, external_id, created_by, created_at, UNIQUE (source, name))
group_members(group_id, user_id, added_by, added_at, PRIMARY KEY (group_id, user_id))
group_roles(project_id, group_id, role, environments, added_by, added_at, PRIMARY KEY (group_id, project_id))
deleted_group_roles(...the same columns..., PRIMARY KEY (project_id, group_id))
group_fanout(event_id, user_id, PRIMARY KEY (event_id, user_id))  -- who a group event may have cut off
thing_shares(project_id, kind, ref, source, access, x, y, shared_by, shared_at, PRIMARY KEY (project_id, kind, ref))  -- source: the project it belongs to
shortcuts(user_id, kind, ref, added_at, PRIMARY KEY (user_id, kind, ref))  -- kind: org, project or a resource kind
project_event_heads(project_id PRIMARY KEY, seq)  -- each project's head; '*' the live feed's, '*floor' what's pruned
project_events(project_id, seq, at, kind, subject, data, gseq, PRIMARY KEY (project_id, seq))  -- gseq: the sequencer's, NULL until stamped
feed_state(name PRIMARY KEY, value)  -- the cursors' key
provisioning(kind, ref, state, error, at, PRIMARY KEY (kind, ref))  -- only while not ready
```

Projects from before owners become the operator's: a one-time migration moves the old tables
aside, creates these and copies the rows (with their description and icon, when they had them).
Projects from before members get their maker as their owner (`workspace-members`, once). Deleting
a project deletes its members, invites and homes in the same write.

`member_events` is the outbox: every membership change records its event in its own transaction,
and rolld acts on it after the write (roll's audit log, `product=workspace`; a removal revokes the
person's tokens confined to the project, D7), claiming each for a minute first and retrying until
it's done. A group change that may cut people off (a role removed or narrowed, people taken out,
the group deleted) keeps them in `group_fanout` in its write; the outbox then looks at them 500 at
a time and writes one `group.lost` per person, naming the projects where what they hold now (their
own role or another group's) no longer covers what the group gave. Someone still there with as
much gets none. The group event's own hooks run once that's done. A `group.lost` revokes the
person's tokens confined to each project only where they reach it in no other way, and roll
secrets checks what they made. Members' own events are claimed before groups', so a big group's
fan-out never holds up a removal; a request runs one round of the outbox, and rolld's tick works
off the rest.

- A project id is `prj_` followed by 12 random characters of lowercase base32.
- Times are unix milliseconds.
- A resource belongs to at most one project of each owner.

## Values

- **Name**: 1–48 characters of `[a-z0-9-]`, not starting or ending with `-`. Names are unique per
  owner.
- **Kind**: `postgres`, `redis`, `stream`, `bucket`, `nosql`, `search`, `queue`, `tasks`, `repo`,
  `service` (a roll apps service, docs/apps/README.md; roll apps places a new service on its
  project's canvas itself) or `mcp_upstream` (an upstream MCP server roll's gateway fronts,
  docs/mcp.md "In a project"; registered in a project, it's at home there and placed on its
  canvas by the gateway, and the project's members reach it by role), `ci` (the GitHub Actions jobs of a
  repository on GitHub that run on roll, docs/code/ci-actions.md: a way to them that owns nothing, so taking it off
  changes no workflow), `sqlite` or `mysql`.
- **Ref**: the product's own id, 1–200 characters. It is a Postgres project id, a Redis database
  id, a stream id, a bucket name, a NoSQL database id, a search cluster id, a queues vhost name (its id finds the same card), a
  Tasks server's id (`tsk_…`, or its name when it was made at `/_roll/tenants`), `owner/name` for a repo (for `ci`, its name on GitHub), a service id (`svc_…`), or an upstream MCP server's id
  (`mcpu_…`, never its name), or a SQLite (`sq-…`) or MySQL (`my-…`) database's id. In a path it is
  one percent-encoded segment (`acme%2Fsite`).

## Routes

Bodies are JSON. Every error is `{"error": string}`, plus a `code` when a product refused a delete.

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/workspace/projects` | | `Project[]`, oldest first |
| `POST /v1/workspace/projects` | `{name, description?, icon?, org?}` | 201 `Project`; with `org` (a name or `org_…`) it's the org's, made by one of its admins (docs/orgs.md) |
| `POST /v1/workspace/projects/{id}/transfer` | `{org}` or `{"to": "me"}` | `Project`: moved into the org, by an admin of both, or out of its org to the admin asking (docs/orgs.md, "Transfer") |
| `GET /v1/workspace/projects/{id}` | | `Project` |
| `PATCH /v1/workspace/projects/{id}` | `{name?, description?, icon?}` | `Project` |
| `DELETE /v1/workspace/projects/{id}?confirm=` | | 204 |
| `PUT /v1/workspace/projects/{id}/resources/{kind}/{ref}` | `{x, y}` | `Resource` |
| `DELETE /v1/workspace/projects/{id}/resources/{kind}/{ref}` | | 204 |
| `PATCH /v1/workspace/projects/{id}/canvas` | `{positions: {<key>: {x, y}}}` | `{moved: string[], missing: string[]}`: cards that are already here, moved ([Moving cards](#moving-cards)) |
| `GET /v1/workspace/projects/{id}/can?resource=&after=` | | what the caller may do on each card ([What you may do here](#what-you-may-do-here)) |
| `GET /v1/workspace/projects/{id}/members` | | `Member[]` (emails only for its admins) |
| `GET /v1/workspace/projects/{id}/events?after=&limit=&kinds=&latest=1` | | `{events: [{seq, at, kind, data}], next}` ([Events](#events)) |
| `GET /v1/workspace/feed?after=&limit=&latest=1` | | `{events: [{cursor, project, at, kind, data}], next}` (opaque cursors; 410 `{code: "resync", next}`); with `Accept: text/event-stream`, the same events as they're stamped ([The live feed](#the-live-feed)) |
| `PATCH /v1/workspace/projects/{id}/members/{user}` | `{role?, environments?}` | `Member` |
| `DELETE /v1/workspace/projects/{id}/members/{user}` | | 204 |
| `DELETE /v1/workspace/projects/{id}/members/me` | | 204: leave |
| `GET /v1/workspace/projects/{id}/invites` | | `Invite[]` (pending; never a token) |
| `POST /v1/workspace/projects/{id}/invites` | `{email, role, environments?}` | 201 `Invite & {url}` |
| `DELETE /v1/workspace/projects/{id}/invites/{invite}` | | 204 |
| `GET /v1/workspace/projects/{id}/homes` | | `{kind, ref, name}[]`: what the project is still home to, which its delete would refuse for (below). For whoever may delete it (403 to its other members); 503 when a product can't say |
| `PUT /v1/workspace/projects/{id}/homes/{kind}/{ref}` | | `{kind, ref, project}` |
| `GET /v1/workspace/roles` | | `{roles: [{role, rules}], products, developer_default}` |
| `GET /v1/workspace/invites` | | the signed-in person's pending `Invite[]`, each with `inviter`: the handle of who sent it, or null |
| `POST /v1/workspace/invites/{invite}/accept` | | `Member`; `{invite}` is its id or its link's token |
| `POST /v1/workspace/invites/{invite}/decline` | | 204 |
| `GET /v1/workspace/shortcuts` | | the signed-in person's `Shortcut[]` they still reach, newest first ([Shortcuts](#shortcuts)) |
| `PUT /v1/workspace/shortcuts/{kind}/{ref}` | | `Shortcut`; `kind` is `org` or `project` (`ref` its id) or a resource kind; `project` is null for an org; 404 unless it's an org they're in, or in one and they reach it |
| `DELETE /v1/workspace/shortcuts/{kind}/{ref}` | | 204 |
| `/v1/orgs…`, `/v1/org-invites…`, `/v1/org-names…` | | orgs, their members, invites, base permissions and names: docs/orgs.md |
| `GET /v1/workspace/projects/{id}/groups` | | `GroupRole[]` |
| `PUT /v1/workspace/projects/{id}/groups/{group}` | `{role, environments?}` | `GroupRole` |
| `DELETE /v1/workspace/projects/{id}/groups/{group}` | | 204 |
| `PUT /v1/workspace/projects/{id}/orgs/{org}` | `{role, environments?}` | `GroupRole`: the project is shared with the org ([Sharing with an org](#sharing-with-an-org)) |
| `DELETE /v1/workspace/projects/{id}/orgs/{org}` | | 204: it isn't any more |
| `PUT /v1/workspace/projects/{id}/resources/{kind}/{ref}/shares/{with}` | `{access, at?: {x, y}}` | `SharedTo`: one thing of this project is shared with project `with`, `access` `view` or `use` ([Sharing one thing](#sharing-one-thing)) |
| `DELETE /v1/workspace/projects/{id}/resources/{kind}/{ref}/shares/{with}` | | 204: it isn't any more; 404 if it wasn't |
| `GET /v1/workspace/groups` | | `Group[]` the caller sees, by name |
| `POST /v1/workspace/groups` | `{name, description?}` | 201 `Group` |
| `GET /v1/workspace/groups/{group}` | | `Group` |
| `PATCH /v1/workspace/groups/{group}` | `{name?, description?}` | `Group` |
| `DELETE /v1/workspace/groups/{group}` | | 204 |
| `GET /v1/workspace/groups/{group}/members?after=&limit=` | | `GroupMember[]`, by user id, up to 500 |
| `PUT /v1/workspace/groups/{group}/members/{user}` | | 204 |
| `DELETE /v1/workspace/groups/{group}/members/{user}` | | 204 |
| `GET /v1/workspace/projects/{id}/elevation-policy` | | `ElevationPolicy` |
| `PUT /v1/workspace/projects/{id}/elevation-policy` | `ElevationPolicy` | `ElevationPolicy` |

- `PUT` adds the resource, moves it on the canvas, or moves it from another project of the same
  owner, in one write.
  `added_at` changes only when the resource joins a project.
- A product's hook runs after a canvas gains or loses a resource (`Workspace::on_canvas`, with
  the project's id; a move between projects tells both), outside the write and on the node that
  made the change. roll previews discovers the project at once, so a repo taken off a canvas has
  its previews go on the next pass (docs/previews.md, "Converging"). A hook that's missed (a
  crash after the commit) is the sweep's to find.
- `DELETE` of a project removes the project and its membership rows, once every product that
  registered a veto (`Workspace::before_delete`) agrees; a refusal is answered as the product gave
  it, `{"error", "code"}`. roll secrets refuses while the project holds secrets: 403 for anyone
  who isn't an admin of them, 409 `project_holds_secrets` until `?confirm=` repeats the project's
  name or id (docs/secrets.md, "Deleting the workspace project").
- A project that's still home to something isn't deleted: 409 `not_empty`, naming all of it
  (`crates/rolld/src/homes.rs`), before anybody is asked about its secrets. It would go on running and
  costing where nobody in the project finds it. Each product is asked whether its thing is there, and
  a 503 says that one couldn't answer, or doesn't run on this node. Apps are the project's own list in
  roll apps; a deleted one that could still be restored doesn't count, and isn't restored once its
  project is gone. Nor does a roll sqlite or roll mysql database in the trash. What has no home anywhere (an admin's create that names no project gives none, and a bucket, a queues host
  or a Tasks server can't have one) counts for the only canvas it's on; the refusal says that taking it off the canvas is a way out for who can neither
  delete nor move it. A repo doesn't
  count: it's its owner's; nor does a person's own search cluster that's only on the canvas. What gets
  a home or a place on the canvas while the products are asked stops the delete too (409, try again),
  and an app being made or restored in a project that goes meanwhile isn't (400).
- A deleted project and its canvas, members and homes are kept apart (`deleted_projects`,
  `deleted_resources`, `deleted_members`, `deleted_homes`) for at most 91 days, so a product's
  recovery can bring them back (`Workspace::restore`: not over another project of the same name; a
  resource since placed elsewhere, or a home set elsewhere since, stays there). Each kept home
  comes back only if every product's `in_restore` hook says so, inside the restore's transaction
  once the members are back (`HomeBack`: yes, no, or only if a given person is an admin or owner
  there then); the rest go with the kept rows. Its pending
  invites end at the delete. A product that purged what it kept drops them
  (`Workspace::forget_deleted`).
- `PATCH` changes only the fields it has; `"icon": null` goes back to the default.
- 400: a bad name, description, icon, kind, ref or body (`x` and `y` must be finite numbers), or a new card or home of
  something whose product isn't released and is off on this node.
- A stored card of a kind that this server doesn't know (a newer release wrote it, before a rollback or during a deploy) is left
  out of every answer, and its project can't be deleted here (409).
- 404: no such project (or another owner's), or (`DELETE` of a resource) the resource isn't in
  that project.
- 409: `{"error": "a project named X exists"}`.

### Moving cards

`PATCH …/canvas` sets where cards stand and changes nothing else. A drag sends one, a tidy (or its
undo) all of them, in one write.

- The keys are the canvas's `<kind>:<ref>`, and `secrets` for the Secrets card, whose place is the
  project's `secrets_at` (`null` until the dashboard first shows it to somebody who may move cards).
- A card that isn't on this canvas (any more) is named in `missing` and left alone; the others
  move. It never adds a card or brings one over from another project: that's `PUT …/resources/…`.
- 1 to 1000 cards; any other field, in the body or a position, is a 400.
- It takes `write` on the project's part `canvas`: a developer has it, an admin's `write` on the
  project covers it, a viewer hasn't. `project.arrange` below says whether the caller does.

### What you may do here

`GET /v1/workspace/projects/{id}/can` says what the caller may do on the project's cards, so a page
knows which buttons to show before it asks for anything. It's `crates/roll-access/src/can.rs`; the
dashboard reads it with `canDo` (`lib/workspace-api.ts`), and no page reads it its own way.

```
{
  "project": { "can": ["read"], "ask": [], "arrange": true, "create": ["redis", "service"] },
  "resources": {
    "secrets": {
      "protected": true, "can": ["read"], "ask": ["write", "reveal"], "members": true,
      "environments": {
        "production":  { "protected": true,  "can": ["read", "write", "reveal"], "ask": [],
                         "until": { "write": 1798040700000, "reveal": 1798040700000 } },
        "development": { "protected": false, "can": ["read", "write", "reveal"], "ask": [] }
      }
    },
    "redis:db_x": {
      "protected": true, "can": ["read"], "ask": [], "members": true,
      "environments": {
        "open":      { "protected": false, "can": ["read", "write", "reveal"], "ask": [] },
        "protected": { "protected": true,  "can": ["read"], "ask": [] }
      }
    },
    "repo:acme/api": null
  },
  "until": 1798040700000,
  "next": null
}
```

- **`can`** is what goes through now, **`ask`** what doesn't but may be asked for: a role for a while
  that the project's policy offers (docs/permissions.md), or what a token's rules ask a person about.
  An action in neither is a no. The actions are the gate's: `read`, `write`, `delete`, `reveal`,
  `deploy`, `admin`. What takes two of them (a new Redis password: `admin` and `reveal`) needs both.
  It's about a card or an environment as a whole, so two requests can still get a no: one in a
  folder, on a key or an index that a guardrail names, and one only a lasting `admin` may make
  (secrets' policies and reviews, a preview's approval and sign-off) from somebody who has the role
  for a while.
- **The keys** are the canvas's `<kind>:<ref>`, and `secrets` for the project's secrets, which are
  on every canvas without being placed. A service and Secrets have `environments`, by name. A Redis
  database and a search cluster have two, `open` and `protected`: each of their branches has a mark
  of its own, and this is what holds for a branch with either.
- **A card's own answer** is its own mark's where the card has one (Redis, search). Elsewhere it
  holds in every environment, never more: in each one it has, listed or not,
  and in a protected one nobody made yet. It's what a page goes by for an environment that isn't in
  `environments`, so a developer's is `["read"]` even where nothing is protected today.
- **`protected`** is true when the card, or any environment of it, is; null when its product has no
  such mark (Postgres, streams, queues, NoSQL).
- **`members`** is whether the project's people reach the card by their role here, whoever asks: false
  where its product isn't open to members, and for something at home in another project or nowhere,
  unless one of the project's owners owns it ([Homes](members.md#the-canvas-rule)). It's what a page
  says before somebody is invited.
- **What the caller may not read isn't named:** `environments` leaves out one whose `can` has no
  `read`, and `protected` is null for a card nothing of which they read.
- **`null` for a card:** the gate can't say. Its product decides about people itself (roll code's
  repos), and the page goes by the product's own answer; or what the card is about couldn't be read
  just now, where the gate would answer 503: ask again. It's never "you may not".
- **A card that isn't there is a no**, and so is everything until the answer has come. A `resource`
  asked for that isn't on this canvas is missing, as one that doesn't exist is.
- **`project`** is the project itself: `write` adds cards, takes them off and changes its name (an
  admin's; a developer makes what `create` names, and it's placed as it's made), `admin` is for its
  people. `arrange` is whether they may move cards ([Moving cards](#moving-cards)): without it
  nothing on the canvas drags. `create` has the kinds they may make here now. A repo is never among
  a person's: roll code decides about those. A Tasks server is only among a roll admin's.
- **`until`** beside a `can` says when each borrowed action in it ends (ms): one that came with a role
  for a while, or a token's rule for a while. It names only those, and is left out when there are
  none; what the caller has for good isn't in it. The answer's own `until` is the first moment
  anything ends, a token's own end included; null when nothing does.
- **Asking again:** on `member.*`, `group.*` and `resource.*` in the project's events, at `until`,
  when the window gets focus, and after a 403. A changed protection mark and a decided ask aren't
  in the events yet.
- **Limits:** 200 cards a page, by key (`next` is the last one's, for `after`); 200 `resource`
  parameters; 100 environments a card, with `"more": true` beyond them.
- Whoever doesn't see the project gets its 404. It's decided on every request by the evaluator every
  request meets, guardrails included, and never cached. It's never what lets anything through: each
  request is decided when it's made, and a token's daily quota, an agent's approvals and unusual use
  are only read there.

### Members

docs/members.md is the design; these are its v1 routes.

- `Member`: `{project, user, handle, email?, role, environments, added_by, added_at, inactive?}`.
  `role` is `viewer`, `developer`, `admin` or `owner`; `environments` narrows a developer (null:
  every environment that isn't protected, D3); `inactive` is a person who can't sign in now.
- `Invite`: `{id, project, project_name, email, role, environments, state, created_by,
  created_at, expires_at}`. `POST …/invites` answers it with `url` once
  (`<web>/dashboard/invites?token=rlv_…`, checksummed so leak scanning knows it), mails it to the address when it has an account, and
  stores only the token's hash. The link works for 7 days, once, for that address only; a new
  invite to the same address replaces the old one. The answer is the same whether or not the
  address has an account (D5: one without waits until roll's operator or an admin makes it).
- Managing members (invites, roles, removal, homes) needs `admin` on the project, and a role is
  given, changed or taken away only when the caller's own rules cover it: an admin manages up to
  admin, only an owner makes, demotes or removes owners. 403 `{code: "forbidden"}` otherwise.
- 409 `{code: "last_owner"}`: the change would leave a person's project with no owner who can sign
  in. The operator's projects never run out (D8: they take members too).
- `members/me`, `GET /v1/workspace/invites` and accepting or declining are the signed-in person's
  own. Accepting takes their session (never a token) and their account's address must be the
  invite's; every failure is the same 404.
- `PUT …/homes/{kind}/{ref}` needs `admin` outright on the resource where it is now, as placing
  one does, and from a person (their session or their token) that `Owners` says it's theirs, or that
  it's at home in a project they're an admin of (`Workspace::hands_over`; never an app, which roll
  apps moves). So whoever runs both projects moves it, also to another owner's: that owner pays for
  it from then on, and its card goes along in the same write (`resource.removed`, reason `moved`, and
  `resource.placed`). Out of an operator's project it's placed on the new owner's canvas the same way,
  and the operator's own card stays. Moving a home away from another project takes being that project's admin, and, for a
  resource that's still a person's own (`Owners::has_person_owner`: a home being settled), being
  that person (403 otherwise; the operator may). A kind outside `HOME_KINDS` is a 400.
- A product's hook runs after a home is set (`on_homed`), in another database: a crash between
  the workspace's commit and the product's record of it loses the product's side. roll search
  fails closed there: its next pass drops a home it holds no hand-over for, logged at warn with
  the cluster's id (docs/search/architecture.md, "Who sees a cluster").
- A new invite to an address replaces a pending one only when the caller may give the role it
  names (409 otherwise); a member removed or demoted loses the pending invites their role no longer
  gives, in the same write.

### Groups

docs/members-v1-1.md is the design; these are its phase 1 routes (groups and SCIM groups), and
its phase 2 policy (below).

- `Group`: `{id, name, description, source, external_id?, members, created_by, created_at, yours?}`. `id`
  is `grp_` and 12 random characters of lowercase base32; `source` is `roll`, or
  `scim:<SSO connection>` for a group an identity provider keeps over SCIM (docs/accounts.md);
  `members` is how many people are in it; `yours` (a person's list only) says the caller is in it.
- `GroupRole`: `{project, group, name, source, role, environments, members, added_by, added_at}`. An org
  the project is shared with is one too, with `source` `org:<org id>` and the org's name.
  `role` is `viewer`, `developer` or `admin`: a group never holds `owner` (D10, a 400).
- `GroupMember`: `{user, handle, email?, added_at}`; `email` only for the operator.
- A person's rules on a project are the union of their own membership's and each of their groups'
  roles there, read in one query on every request (never cached). `Project.role` is the highest.
  A project a person reaches only through a group lists for them as any other.
- `POST`, `PATCH`, `DELETE /v1/workspace/groups…` and its members are the operator's and roll's
  admins' (D12; a person gets 403). A SCIM group's name and members are its provider's: 403
  `{code: "managed"}`; deleting one works once its connection's SCIM groups are off.
- `GET /v1/workspace/groups` (and one group, and its members) shows the operator every group, and a
  person the groups they're in and those with a role on a project they're an admin of; any other
  is a 404.
- `PUT …/groups/{group}` needs `admin` on the project; the role, and the one it replaces, must be
  covered by the caller's own rules (403 `forbidden`), and a person must be in the group (D11: the
  operator, or a project admin who is in the group). "The operator" is the operator itself or an
  admin's session: a scoped token (an operator's too) never gives a group a role, nor makes or
  changes groups. `DELETE` needs the old role covered.
- A SCIM group's members are its provider's while its connection's SCIM groups are on. While
  they're off, the operator may take people out of it (not add them); once the connection is
  removed, its groups go (rolld's tick drops any a crash left behind).
- Someone in a project only through a group can't leave it (`DELETE …/members/me`) or be removed
  from it as a member: 409 naming the group, which roll's operator or an admin changes.
- Nobody invites themselves (403), and an invite its own maker would accept is refused: a role
  held through a group never turns into a direct one by itself.
- A deleted account leaves its groups too (one `group.member_remove` each).
- `ElevationPolicy` (docs/members-v1-1.md, "The project's policy"): `{enabled, approvals,
  protected_approvals, approvers, max_for, roles}`. A project without one answers the default:
  off (D13), 1 approval and 2 when the elevation reaches a protected environment or names none
  (D14), approvers `["role:admin", "role:owner"]`, `max_for: "8h"` (D17; `15m`, `1h`, `4h`, `8h` or
  `1d`), roles `["developer", "admin"]`. Approvers are `role:admin`, `role:owner`, `group:grp_…` or
  `usr_…`, 1 to 20 of them (400 otherwise). Reading it takes `read` on the project; setting it,
  `admin` by the caller's standing role (an elevation has no workspace rule), audited as
  `elevation.policy`. It's kept on the project row, so it goes aside and comes back with it.
  The elevations themselves are roll-access's (`/v1/access/elevations`, docs/permissions.md).
- Limits, each a 409 `{code: "limit"}` naming it: 10,000 groups; 10,000 people in a group; 100 groups
  a person is in; 200 projects a group has a role on; 50 groups with a role on a project; 1,000
  projects in a person's grant (any member who'd pass it refuses the group role).
- A deleted project's group roles are kept apart with it (`deleted_group_roles`) and come back with
  `Workspace::restore`, except those of groups deleted since (dropped, each a `group.role_remove`
  in the audit log).

### Sharing with an org

docs/orgs.md, "Sharing a project", has the rules. An org's people are a group roll keeps (`source`
`org:<org id>`, `crates/roll-workspace/src/org_shares.rs`), made at the org's first share and changed in the same
write as the org's members; a share is its role on the project, so all of the above holds for it. Such a group
is in no list of groups, counts towards no limit on them, and can't be renamed, filled or deleted (403 `managed`).

`Project.shared_with` is `{id, name, display_name, role, by?}[]`, left out when empty: the orgs it's shared with, a
person seeing those they're in; `by` is the handle of who shared it.

### Sharing one thing

One thing of a project (a database, say) can be shared with another project, without the rest of the project it
belongs to: `crates/roll-workspace/src/thing_shares.rs`. It stands on the other project's canvas too, and that
project's people work with it. It's the thing itself and never a copy; it stays where it is, and its owner goes on
paying for it.

- **What**: `postgres`, `redis`, `sqlite`, `mysql`, `search`, `mcp_upstream` and `service`. Anything else is a 400
  that says to share its project, or to invite people to it.
- **Who**: an admin of the project it belongs to, who is an admin or owner of the other project too. So nobody puts
  something on a stranger's canvas, and what was shared with a project isn't passed on from there.
- **For what** (`roll_auth::roles::shared_rules`): `view` is a viewer's rules on that one thing. `use` is the
  person's own role in the project it's shared with, only its `read`, `write` and `reveal`: never `delete`, `deploy`
  or `admin`. Who is a viewer there only reads it, and a developer's role keeps its environments. An upstream MCP
  server's credential is never revealed. An app is shared to `view` only (400): it runs with its project's secrets, so
  whoever changes it reads them.
- **It's no home.** `resources`, `homes` and `Workspace::trusts` know nothing of a share, so the other project's
  secrets, links and tokens confined to it get nothing by it: a token made for that project doesn't reach the thing.
  A person's session gets the rules, read with their memberships on every request.
- **It ends at once** when an admin of its project stops it, or the other project's takes the card off
  (`DELETE …/resources/{kind}/{ref}`, as any card); when the thing is deleted or moves to another project; and when the
  other project gets another owner. A person's own project shares only while that person is in the other project. A
  deleted project's shares count for nothing, and are back with it on a restore.
- **A password stays known.** Who read the thing's password while it was shared can go on connecting with it. Ending
  the share doesn't change it: the dashboard and `roll projects unshare` say so.
- **Answers.** The other project's answer has the card with `shared_from: {org?, access, by?}` (whose it is, never
  which project it's in). The thing's own card has `shared_to: {project, name, org?, access, by?, at}[]`, for
  whoever manages its project. Its `shared` field ([below](#where-a-cards-resource-belongs)) is about places and says
  nothing of this.
- **Events.** The other project hears `resource.placed` with `shared: true`, and `resource.removed` with the reason
  `unshared`; the thing's own hears `resource.changed` with `part: "shared"`. Both are in roll's audit log as
  `resource.share` and `resource.unshare`. What the thing itself says (`resource.state`, `resource.changed`) goes to
  both.
- At most 100 things are shared with a project, and one thing with 100 projects.

### Events

`GET …/projects/{id}/events?after=<seq>&limit=&kinds=` is what changed in a project (who holds a
role on it, the project itself, what's on its canvas), in order after a cursor: a follower asks with its last `next` instead of polling the
members list. It's what roll MCP's `workspace.event` reads (mapped by roll MCP's feed table), as
`secrets.event` reads roll secrets' feed (docs/secrets.md, "Events"). It answers
`{events: [{seq, at, kind, data}], next}`. `limit` is 1–500 (default 100). `kinds` is
comma-separated: exact names, or a family as `member.*`; an unknown one is a 400. `?latest=1`
answers `{events: [], next}` at the head, for a follower that starts from now (with `after`: 400).

- **Who reads it:** whoever sees the project's members (`R` on the project in the catalogue:
  its members, and admins); anyone else gets the members route's 404. Its rows aren't per
  environment, so nothing is filtered by one.
- **The cursor.** Each event is written in the change's own write, and its `seq` is taken there
  from the project's head row (`project_event_heads`), incremented under its row lock (a second
  writer on Postgres waits for it, or loses a serializable race and runs again; SQLite has one
  writer). Rows therefore commit in `seq` order, and a follower past 7 has already been able to
  see 6. Never a Postgres sequence: its values commit out of order, and a follower would skip one
  forever. `next` is past every row read; a page a `kinds` filter cut short moves it to the head.
  `tests/api.rs`'s `two_nodes_changing_roles_never_leave_a_gap_a_follower_has_passed` checks it
  (on Postgres too, with `ROLL_CODE_TEST_DATABASE`).
- **Never a secret.** `data` holds person and group ids, handles, group names, roles and
  environments, reasons, and always `actor`. Never a token or code; an invite's `email` only for
  the project's admins, who see it in the invites list.
- A deleted project's feed goes with it (404), and comes back with it on a restore, going on from
  its cursor; it's dropped for good when the project is (`Workspace::forget_deleted`, or past
  91 days).

| Kind | When | `data` |
| --- | --- | --- |
| `member.added` | the project's maker (`via: "created"`), or an invite accepted (`via: "invite"`, right after its `invite.accepted`) | `user`, `handle`, `role`, `environments`, `via`, `invite` and `invited_by` (an invite's) |
| `member.removed` | someone was removed (`reason: "removed"`), left (`left`), their account was deleted (`offboarded`: one in each project they were a member of), or the project moved out of their org and they hold no role of their own on it (`org_transfer`; `role` null) | `user`, `handle`, `role`, `environments`, `reason` |
| `member.role_changed` | a member's role or environments changed (a change to the same role is none) | `user`, `handle`, `from` and `to` (`{role, environments}`) |
| `member.deactivated` | a person's account can't sign in any more (an admin or SCIM disabled it; roll accounts' offboarding outbox): one in each project they reach, directly or through a group. They stay members (counting for nothing) until it's enabled again; a deleted account is `member.removed` | `user`, `handle` (their id: the account can't be looked up), `role` (their highest there) |
| `group.role_set` | a group was given a role on the project (`from: null`), or its role changed; an org it's shared with too | `group`, `name`, `from`, `to`, `org` (its id, for an org) |
| `group.role_removed` | a group's role was taken away (`reason: "removed"`), or the group was deleted (`group_deleted`, also when it was deleted while the project was and the project came back). An org's share also ends by `org_removed` (from the org's side), `owner_left` (its owner left the org) and `moved_in` (the project is the org's own now) | `group`, `name`, `role`, `environments`, `reason`, `org` (a share's) |
| `invite.sent` | an invite was made | `invite`, `email` (admins only), `role`, `environments`, `expires_at` |
| `invite.accepted` | an invite was accepted | `invite`, `user`, `handle`, `role`, `environments` |
| `invite.revoked` | an invite stopped working unused: `reason` is `revoked`, `replaced` (a new invite to the same address), `declined` (with `user`, `handle`), `inviter_role` (its inviter's role no longer gives it), `inviter_offboarded` or `leaked` | `invite`, `role`, `environments`, `reason` |
| `project.created` | the project was made (the first event of every project) | `name`, `owner` |
| `project.updated` | its name, description or icon changed, its Secrets card was moved, or it moved into or out of an org | `name`, `description` (each `null` when unchanged), `icon` (whether it changed: never the picture); the Secrets card moved: `secrets_at` (`{x, y}`) alone; a move: `owner` |
| `project.deleted` | it was deleted (kept to be restored) | `name` |
| `project.restored` | it came back | `name` |
| `resource.placed` | a resource was put on its canvas (a person, a bot through the API, a create placed with `X-Roll-Project`), moved on it, or moved here from another project | `kind`, `ref`, `x`, `y`, `added_at`, `moved` (from another project, never which), `provisioning` ([Provisioning](#provisioning), or `null`), `shared` (`true` when [it's shared with the project](#sharing-one-thing)) |
| `resource.removed` | a resource was taken off: `reason` is `removed`, `moved` (to another project, never which), `deleted` (its product deleted it, `Workspace::forget_resource`), or `unshared` ([it isn't shared with the project any more](#sharing-one-thing)) | `kind`, `ref`, `reason` |
| `resource.state` | a resource's provisioning flipped ([Provisioning](#provisioning)) | `kind`, `ref`, `state` (`creating`, `ready`, `failed`), `error` |
| `resource.changed` | a part of a resource changed state in its product ([Parts of a resource](#parts-of-a-resource)); wired when roll search's connectors land (#2970) | `kind`, `ref`, `part`, `id`, `state`, and the part's own fields (`count`, `reason`) |

The members page's history reads only `member.*`, `group.*` and `invite.*`.

A group's members coming and going changes what its people hold here too, but those are the
group's records (roll's audit log), not the project's: they aren't events here.

### The live feed

`GET /v1/workspace/feed` is every project's events in one sequence, for whoever follows all the
projects they reach at once: the dashboard (sidebar, Home, the canvas, a bot's receipts) and roll
MCP's `workspace.change`. "Everything is realtime": what a bot or a teammate makes shows up as it's
written, never at the next poll. Code: `crates/roll-workspace/src/feed.rs`.

- **The sequencer.** A write records its events with the project's own `seq` only, under that
  project's head row; nothing it holds spans projects. One node at a time, the holder of the lease
  `singleton:workspace:feed` (a node on its own holds it), stamps committed rows with the next
  `gseq` (`Workspace::sequence`): a batch of up to 1,000 rows per write, claimed so a second
  sequencer waits, a project's rows in `seq` order. A write's commit wakes it
  (`roll_workspace_seq`: Postgres `NOTIFY`, reaching every node; SQLite in process), with a 2 s
  backstop. Only it gives `gseq` out, so stamped rows appear in `gseq` order with no gap a follower
  could pass. Readers read only stamped rows: an event reaches the feed a pass after its commit
  (milliseconds; up to 2 s if a wake is lost, longer only while no node holds the lease).
- **One reader per node.** The sequencer's commit wakes every node's reader
  (`roll_workspace_feed`); it reads the newly stamped rows once and hands them to that node's
  streams in memory. A stream reads the table itself only to catch up (its cursor from before, or
  when it fell behind the reader), and then only the projects its caller reaches
  (`project_id IN (…)`, on the index `(project_id, gseq)`), never every tenant's rows. The
  notification carries no project ids: the reader reads only what's past its own mark, which is
  exactly what's new.
- **Who sees what, now.** A stream holds the set of projects its caller reaches (a member, through
  a group, or through an org: as `GET …/projects/{id}`) and their grant reads (`R`,
  `Actor::allowed`). Before it hands anything over, and every 15 s, it asks again whether its
  session or token still works (roll accounts' `session_live`, roll-access's `try_grant` and
  `try_within`) and reads the grant again (`try_session`, elevations included); an admin's session
  (which reads as the operator) is asked whether they're still one. One that doesn't work any more,
  or no longer reads as it did, gets `event: reset` with `{code: "credential"}` and the stream ends;
  the reconnect is decided again. What the grant allows of a project is asked of every event it
  would hand over, so a token narrowed or an elevation over stops at once. The project set is read again for every event that can change it for this caller (a
  project made in their namespace or one of their orgs, their own `member.*` or `invite.accepted`,
  a role given to one of their groups, a transfer, a loss), and in full every minute (an org's base
  role or a group's members change with no project event). Someone taken out of a project gets the
  `member.removed` (or `member.deactivated`, or an org transfer's `member.removed` with
  `reason: "org_transfer"`) about themselves and nothing of the project after it; its members,
  groups' and org's people get its `project.deleted`. A token must still read a project to hear of
  its deletion; a person always hears of their own removal (a session's rules, and a person's
  token's, were the memberships it took away). A deleted org project's `project.deleted` reaches only
  the org's people who reached it (an admin or owner, or a member while the base project role isn't
  `none`). An invite's `email` only for whoever manages the
  project. A move between projects names neither project to the other.
- **Cursors are opaque.** `next` and each event's `cursor` (`w1…`) are a keyed permutation of
  `gseq` (four Feistel rounds of HMAC-SHA256 under a key kept in `feed_state`), so they say nothing
  of how many events the platform has. `?after=`, `?limit=` (1–500) and `?latest=1` are the
  project feed's; a page answers `{events: [{cursor, project, at, kind, data}], next}`.
- **What's kept.** Events of the high-volume kinds (`resource.*`, `project.updated`) older than 30
  days are deleted by the lease's holder every 10 minutes; who holds a role (`member.*`,
  `group.*`, `invite.*`) and the projects' making, deletion and restoring stay (the members page's
  history reads them). The highest pruned `gseq` is the floor. A cursor below the floor, ahead of
  the head (a database restored), or one this feed never made is answered 410
  `{code: "resync", next}` (a page) or `event: reset` with `{code: "resync"}` and the head as its
  `id` (a stream, which goes on from the head): the dashboard reads everything again, roll MCP
  starts from `next` and says the gap (`truncated`).
- **A stream.** With `Accept: text/event-stream` the route answers SSE: each event as `data:` with
  its cursor as `id:`, `Cache-Control: private, no-cache`. It starts at `Last-Event-ID` (or
  `?after=`), and without either at the head (`?latest=1` is a 400 here). One session or token
  holds at most 8 streams on a node (429 `limit`; counted per credential, so a leaked token never
  holds its person's own tabs out; a cluster allows that many per node).
- The route is any grant's in the catalogue (`R`, `AnyGrant`): the workspace filters each event.

The dashboard (`lib/workspace-store.ts`, `lib/workspace-live.ts`; `lib/workspace-cards.ts` for a
receipt's link, with nothing else imported) reads the feed's head before it reads the projects,
follows the stream from there and applies each event in place, one batch after another in the order
they came: a card placed, moved, taken off or flipping state; a project made, renamed, restored or
deleted. A resource it has no view of yet has its product's list read first, so a card never shows
as missing between its placement and its product's answer. It arrives with `.rise`. A `reset` reads
everything again. A stream refused (401, 403, 429) isn't tried again: the sidebar says "Live
updates paused" with Retry. A full read stays the safety net: every 5 minutes while the stream is
open, every minute while it isn't, never while the tab is hidden (a tab hidden a minute lets its
stream go, and resumes from its cursor when it's back). A canvas opens a card from
`?card=<kind>:<ref>`, which is where a bot's receipt for something it made links.

### Provisioning

A resource a person or a bot makes is on its canvas at once; while its product is still making it,
its card says `creating`, then `ready` (the card shows what its product says), or `failed` with
why. `Workspace::provisioning(kind, ref, state, error)` keeps it (the `provisioning` table, keyed
by the resource whatever canvases it's on; `ready` deletes the row) and writes a `resource.state`
event in every project whose canvas it's on, in one write; telling the same state again writes
nothing. A placement made while it's being made carries it (`resource.placed`'s `provisioning`,
and `Resource.provisioning` in every project read). Each product tells it where it already knows:

| Kind | Creating | Ready | Failed |
| --- | --- | --- | --- |
| `repo` (an import from GitHub or another host) | the repo is made with an import (`Code::on_provisioning`, rolld hands it on) | the import's `done` | the import's `error`, its words |
| `service` (roll apps) | its first production deploy starts with nothing live | a deployment goes live in production | that first deploy failed or was canceled with nothing live (roll's words, never the build's output) |
| `postgres`, `redis`, `nosql`, `search`, `stream`, `bucket`, `queue`, `tasks`, `mcp_upstream`, `ci`, `sqlite`, `mysql` | — | made in the create's own request: placed means ready | the create's own error |

roll apps says `ready` from the one place production's active deployment changes, right after
`Store::switch_active` succeeds. A tell that's lost (a crash after the product's commit, before the
tell) is the sweep's: the lease's holder asks the product about every resource `creating` for more
than 10 minutes (`Workspace::probe`, each product's answer: roll code's `import_probe`, roll apps'
`provisioning_probe`, where a canceled first deploy is a failure), clears the ones that are ready or
gone (a `resource.state` event, so the card moves), says the ones that failed, and asks again 10
minutes later about the rest (`asked`; when it started, `at`, stays). The dashboard lets a product's own word win over a
`creating`: a card its product says is running (or failed) shows that.

### Parts of a resource

Some resources have parts that move on their own after they're made: a search cluster's
connectors (`copying` with a `count`, `syncing`, `synced`, `lagging`, `paused`, `failed` with a
`reason`, `pending`). `Workspace::resource_changed(kind, ref, data)` writes a `resource.changed`
event in every project whose canvas the resource is on (nothing on no canvas) and keeps nothing:
the product's own status is the truth (a search cluster's `status.connectors` on its GET), and a
follower reads the product again on the event, as the dashboard does (it reads the kind's list).
Nothing calls it yet: roll search's connectors (#2970, `Control::connector_events()`) wire it when
they land, from that in-process broadcast. The broadcast only triggers a durable event, and one it
drops under lag is caught by the follower's next read of the product (the dashboard's safety read),
never by the feed depending on it.

Postgres is through its public interface only: a project is made in its create, and an endpoint
that sleeps and wakes is the card's state (`Running`, `Asleep`), not its making. A
product's tell is written after its own commit (another database), so a crash in between loses
it: the dashboard's safety read and the product's own state on the card still say the truth.

## Shapes

```ts
type Project = { id: string; owner: string; name: string; description: string; icon: Icon | null; created_at: number; resources: Resource[] };
type Icon = { color?: Color } & (
  | { kind: "monogram"; text?: string } // 1–3 characters; none: from the name
  | { kind: "emoji"; emoji: string }
  | { kind: "image"; url: string } // data:image/png|jpeg|webp;base64,…, at most 200 KiB; never SVG
);
type Color = "slate" | "violet" | "purple" | "pink" | "rose" | "teal" | "cyan" | "green";
type Resource = { kind: Kind; ref: string; x: number; y: number; added_at: number; provisioning?: { state: "creating" | "failed"; error?: string; at: number }; shared_from?: SharedFrom; shared_to?: SharedTo[] };
type SharedFrom = { org?: Org; access: "view" | "use"; by?: string };
type SharedTo = { project: string; name: string; org?: Org; access: "view" | "use"; by?: string; at: number };
type Org = { id: string; name: string; display_name: string };
type Shortcut = { kind: "project" | Kind; ref: string; project: string; org: { id: string; name: string; display_name: string }; added_at: number };
```

A project's resources are ordered by `added_at`.

### Where a card's resource belongs

A project's own answer (the list, one project, and a `PATCH`) says two more things of each `Resource`,
`{home?: "here" | "elsewhere" | "nowhere", shared?: boolean}` (`belongs.rs`). The other answers with a
card in them don't. Nothing decides by them: whether members reach it is
[members.md](members.md)'s "The canvas rule", which a home isn't the only way to pass.

| | The operator and roll's admins | Anyone else |
| --- | --- | --- |
| at home in this project | `home: "here"` | the same |
| at home in another | `home: "elsewhere"` | the same when they see that project, else no `home` |
| at home in none | `home: "nowhere"`, for a kind that has homes (not an app: roll apps keeps its project) | no `home` |
| on another project's canvas | `shared: true` | the same when they see one that has it, else no `shared` |
| on no other | `shared: false` | no `shared` |

A token of the operator's or an admin's with rules of its own counts as anyone else. They see a
project when they're in it and the request's token reads it (a token may be for one project of theirs);
a guardrail on a project isn't looked at here. So what a project they don't see has reads the same as
what nobody has. No answer names the other project.

A field that's left out means "nothing that you see", or that it couldn't be read: the project is
answered without it then.

A description is at most 280 characters. Icon colours are the dashboard's identity colours (`--id-<color>`).
