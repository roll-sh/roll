# Organisations (design)

Status: **v1 built**: orgs, members, invites, base permissions, transfers, renames, the billing
seam, SCIM groups linked to an org ([Groups from an identity provider](#groups-from-an-identity-provider)),
and orgs that belong together ([Affiliated organisations](#affiliated-organisations)).
What v1 leaves out is at the end ([Deferred](#deferred)).

An org is how roll works like GitHub: it owns repositories and projects, its members have roles,
and it's what a billing plan will hang on. Before orgs, roll code had owners of kind `org` that
only the operator could make, with no members: whoever held one of its tokens was it.

The rule behind the design is the one members.md set: **a membership becomes a roll-access
grant**. An org membership adds rules to the person's session grant, built on every request and
decided by the one evaluator (docs/permissions.md). roll-workspace stores who is in an org;
roll-access turns it into rules; roll code reads the person's org reach on every request, the way
it reads their own owner. There is no second permission system, and nothing is cached.

## What others do, and what roll takes

| product | model | what roll takes |
| --- | --- | --- |
| GitHub | an org owns repos; roles owner and member (plus moderators, billing managers); a base permission for members on every repo (none, read, write, admin); teams; outside collaborators; invites by username or email; an org can't lose its last owner; renames redirect | the three roles, the base permission, invites by handle or email, the last-owner rule, redirects |
| Vercel | a team owns projects; owner, member, developer, viewer…; a personal account is a "Hobby team" for billing | a person's own namespace is their "personal org" for billing, keyed the same way as an org |
| Linear | workspace admins and members; guests per team | admins manage members and settings, never more than they hold |

## The model

### An org

```ts
type Org = {
  id: string;                  // org_…, never reused
  name: string;                // in the namespace of handles and roll code owners
  display_name: string;
  kind: "org";                 // the billing seam: "person" for a person's own namespace
  code_owner: string | null;   // its roll code owner (own_…, kind org); null where roll code doesn't run
  base_repo_permission: "none" | "read" | "write" | "admin";  // default read
  base_project_role: "none" | "viewer" | "developer" | "admin"; // default viewer
  member_machines: boolean;    // members' own machines work on its repos; default true
  created_by: string;          // usr_… or "operator"
  created_at: number;          // unix ms
  name_free_at?: number;       // unix ms: nothing is in it, and its name comes free then (Names)
  role?: "owner" | "admin" | "member"; // the caller's, when they're a member
  members: number;
};
```

- **Anyone signed in makes an org** (`POST /v1/orgs`) and becomes its `owner`. The operator can
  too; an org the operator makes has no members until someone is invited. For a bot's rights only
  (its person and asker, docs/code/bots.md §4.1, `OrgReach::bot_orgs_of_owner`), each admin owns
  roll's own orgs: roll's reserved names and the orgs the operator's token made (never one a
  person made, admin or not), as their session reaches them, read on every request. Everything
  else that acts for a person later reads their memberships alone.
- Its name is checked as a roll code owner's (`code_control::names::owner`: 1–39 of `[a-z0-9-]`,
  the reserved names) and must not be a person's handle or another owner. The org's roll code
  owner of kind `org` is made with it, under the same name. roll's own names (`roll`, `rollsh`,
  `roll-sh`: `names::ROLL_OWN`) are reserved for everyone but the operator (an admin's session or
  the operator's token), whose org takes one; the others then redirect to it.
- A **project** has an owner (its namespace): a person (`usr_…`), an org (`org_…`), or the operator
  (empty). Names are unique per namespace, as before.
- A **repository** is owned by a roll code owner; an org's repos are under its code owner.

### Roles

| role | the org | its repos | its projects |
| --- | --- | --- | --- |
| `member` | sees the org and its members | the base permission | the base role |
| `admin` | also changes its settings and base permissions, renames it, invites, changes roles up to `admin`, removes members who aren't owners; makes and transfers repos and projects into it | admin | admin |
| `owner` | everything: also makes, demotes and removes owners, deletes the org | admin | owner |

- **Granting never reaches past the granter.** A role is given only when the granter's own rules
  cover the role's (`roll_auth::roles::may_grant`), as in members.md, so an admin can't make an
  owner, demote one, or remove one.
- **An org always keeps an owner.** Removing, demoting or leaving as the last owner who can sign in
  is 409 `last_owner`.
- One role per person per org. A second role is a change of role.
- Owners and admins stop the org's tokens: they list, suspend and revoke any token whose every rule
  names the org's projects, never resume or widen one (docs/permissions.md, "Org admins").
- Org owners are owners of the org's projects (not only admins): someone has to be able to delete
  a project and make its owners, and the org's owners are who that is. A project in an org's
  namespace never runs out of owners while the org has one.
- Per-project roles from members.md still apply and **add up** with what the org gives (a union of
  rules): a member with base `viewer` who is a project's `developer` is a developer there.

### Base permissions

Set by the org's admins (`PATCH /v1/orgs/{org}`), read on every request:

| base | private repos | public repos |
| --- | --- | --- |
| `none` | nothing (404) | read, as everyone |
| `read` (default) | read and clone | read |
| `write` | also push, write files, open and land changes, work items | also write |
| `admin` | also the repo's settings, webhooks, rename, delete | also its settings |

Org owners and admins are repo `admin` and also **manage the owner** (`Code::manages`): its tokens,
review apps, providers, host connections, billing, agents. A base `admin` member manages repos, not
the org. An agent token (`agent:<name>`) never manages, as before.

`base_project_role` is the role every member has on each of the org's projects (`none` gives
nothing); owners and admins are owners and admins there.

`member_machines` ("Members' own machines", default on) lets a member's own machines (their agents'
laptops and sandboxes, docs/code/agents.md "Agents in roll code") clone the org's repos and publish
to them, as far as that member reaches them, like a laptop cloning its person's org's repos. Off,
only the org's own machines and sandboxes get its repos, and a member's machine is refused saying
so (403 `member_machines`). Read on every grant and every git request one makes.

### Public and private repos

- A **public** repo of an org reads for everyone, signed in or not.
- A **private** repo reads for the org's members whose permission reaches it (the base, or admin
  for owners and admins), and answers 404 to everyone else, as if it didn't exist.
- `GET /v1/code/owners/{org}` lists the public repos to everyone and the private ones to members
  who can read them.

## How it's decided

### Sessions and a person's tokens

`Workspace::memberships_of(user)` (the one read behind a session grant) adds, for each org the
person is in:

- the org itself, as a membership `{project: org_…, role}` whose rules are the workspace product's
  only (`roll_auth::roles::rules`: an `org_` id gets no other product's): member `read`, admin
  `read write admin`, owner `read write delete admin`. The org routes' catalogue rows resolve
  `{org}` (an id or a name) to the org's id, which is "in itself" (`{project: org_…}`), so the
  evaluator decides them from these rules;
- each project in the org's namespace, with the base role (or `owner`/`admin`).

So a person's session, and every token of theirs held `Within` it, reaches exactly what their org
roles allow, decided by the one evaluator. A token's own rules can only narrow it.

### roll code

roll code keeps its own checks (members.md: membership gives no repo access; "code: None in v1"),
and now asks roll-access, on every request, what a signed-in person reaches of each org:
`Access::org_reach(user)` → `code_control::OrgReach`, set by rolld. The answer is per org's code
owner: the repo permission (`read`/`write`/`admin`, or none) and whether they manage it. It's on
the person's caller (`Caller::Owner.orgs`), never cached past the request, so a base permission
changed, a role changed or a member removed takes effect on the next request.

| check | own owner | an org's |
| --- | --- | --- |
| `Code::can_read` | yes | public, or base ≥ read |
| `Code::check_write` | yes | base ≥ write |
| `Code::check_manage` (repo settings) | yes, not an agent | base = admin (owners and admins too), not an agent |
| `Code::owns` (make repos, agents) | yes | org owners and admins |
| `Code::manages` (the owner's settings) | yes, not an agent | org owners and admins, not an agent |

roll code's own owner tokens (`rlc_…`) stay their owner's: a person's own `rlc_` token reaches
their personal repos only. Sessions and roll tokens (`rlt_`, `rlo_`) carry the person's orgs.

### The canvas rule

A project in an org's namespace stands for (`Workspace::trusts`) its homes, what its owners own
(members.md), and the org's own repos (`<org name>/…`). Moving a project into an org doesn't hand
it anything of the person's: their repos count only while they're one of its owners.

Putting a repo on a canvas needs it to be the person's (`Owners::owns`). An org's repo isn't any
person's, so on the org's own projects its owners and admins (admins of its repos) put it there too
(`Workspace::places_for_org`, asked by roll-access's placement check on every request); a member
doesn't, and no one puts it on a personal project.

## Lifecycle

### Create

`POST /v1/orgs {name, display_name?}`: the name is claimed in roll code (its owner of kind `org`)
before the org is written; if the workspace write fails, the code owner is removed again.

### Names

A person makes as many orgs as they like: no plan limits it. What roll holds back is taking names to
keep them from others (`crates/roll-workspace/src/names.rs`):

- **The pace.** A person takes 5 new names one after another, then one a day (429 `too_fast`, saying
  when the next one is). A rename to a new name counts as one. The operator's don't count, so a company
  that needs 20 at once asks roll.
- **A name given up is kept for 90 days.** After a rename it's the org's owners' and admins' to take
  back, for that org or a new one; after a delete, whoever deleted the org's. Nobody else gets it, as an
  org's name or as their handle (409 `taken`, saying how long), and taking it back isn't a new name.
  Until then the old links lead where they did, never to a stranger.
- **Well-known names are kept for who owns the domain.** `stripe`, `google` and about 400 others
  (`crates/roll-workspace/src/well-known-names.txt`, each with its domain) are nobody's org or handle
  (409 `kept_for`) until a person shows that the domain is theirs: `POST /v1/org-names/{name}/proof`
  answers a TXT record for `_roll-name.<domain>`, and asked again once it's there, `proved`. The name is
  then that person's to take for 7 days. Whoever had such a name before keeps it. The operator takes any.
- **A name nobody uses comes free.** An org with nothing real in it for 30 days has its owners and admins
  told (`org.name_unused`, [notifications](notifications.md)), and 14 days later it's renamed to one roll
  makes up (`org-k3v9q2xa`). The org, its members and its settings stay. Real is a repository with code, a
  package, a resource in a project (one shared with it too, when it has more than one person), a bot, a machine, a plan (its own or that of the org that pays for it),
  or an affiliated org that has any of these; not being able to tell counts as in use. Something put in it in
  time keeps the name, and an org emptied later has the 30 days again. The name of one that was in use is
  then kept for 90 days as after a rename; one that never was is anybody's at once. roll's own orgs are left
  alone, and so is a roll without billing (`crates/roll-workspace/src/unused.rs`, once a day for each org,
  on one node; rolld's `OrgUse` says what's in one). `Org.name_free_at` is when, once they were told.
- `GET /v1/code/names/{name}` answers the first three for the caller, with the `domain`.

Making more orgs gives nothing more for free: a person and the orgs they made without a plan have one
free month together (docs/billing.md, "A free month is a person's").

`ORGS_MAX` (1,000 a person, and as many under one parent) is only there so that what every request reads
has an end: at this pace it's years away.

### Invite and accept

1. An admin invites a **handle** or an **email** with a role: `POST /v1/orgs/{org}/invites
   {handle | email, role}`. The role must be covered by the inviter's. The answer has a link
   `<web>/dashboard/invites?org_invite=rlv_…` once (checksummed: leak scanning knows it); it's
   stored hashed, mailed to the person's address when they have an account, and expires in 7 days.
2. The invitee lists theirs (`GET /v1/org-invites`) and accepts or declines one by its id or its
   token, with their **session** only (never a token): `POST /v1/org-invites/{invite}/accept`.
   Accepting checks the signed-in person is the invite's (their user for a handle, their address
   for an email) and that the inviter may still give the role.
3. A failed accept answers the same 404 whatever the reason, so an invite can't be used to learn
   who has an account.
4. **Resending**: `POST /v1/orgs/{org}/invites/{invite}/resend`, by an admin who could give its
   role. In one write the old invite is revoked (`org.invite_revoke`, why `resent`) and a new one
   made for the same person and role with a fresh link and 7 days (`org.invite`); the new link is
   in the answer and mailed as an invite is. The old link no longer accepts.

### Change a role, remove, leave

- `PATCH /v1/orgs/{org}/members/{user} {role}`: admin; both the old and the new role must be
  covered by the caller's.
- `DELETE /v1/orgs/{org}/members/{user}`: admin (an owner needs an owner).
- `DELETE /v1/orgs/{org}/members/me`: any member leaving, signed in.
- Either way the person's open invites to the org, by handle or address, are revoked in the same write,
  and accepting refuses any other made before it; one made afterwards works. Out of a linked group is not out of
  the org: an invite made to them beside the group stands.
- `PATCH /v1/orgs/{org}/members/me {public}`: any member, for themselves only, signed in: whether the org
  shows on their public profile (`GET /v1/code/owners/{owner}/profile`, `orgs`) and they're named
  on the org's own page (the same route for the org's owner, `people`). It's off until they turn
  it on, and nobody sets it for them: an admin can't, and the operator isn't a member. The org's
  page tells everyone how many members it has, and names the private ones only to its members.
- Both `members/me` calls are a person's own: their catalogue rows are `read` (so any member may,
  whatever their role) and `session_only`, so only their signed-in session decides them. Every
  token, their own included, gets 403 `needs_session` naming the org's People tab. Decided
  2026-12-12: a `read` row alone let a token narrowed to reading (a CI token, a read-only MCP
  connection) take its person out of the org or publish their membership.
- 409 `last_owner` when it would leave no owner who can sign in.

Each is one workspace write with its audit row (`member_events`: `org.create`, `org.update`,
`org.rename`, `org.delete`, `org.invite`, `org.invite_revoke`, `org.accept`, `org.decline`,
`org.role`, `org.visibility`, `org.remove`, `org.leave`, `org.join`, `org.join_skipped`, `org.group_link`,
`org.group_unlink`, `org.affiliate`, `org.affiliate_ask`, `org.affiliate_change`,
`org.affiliate_no`, `org.affiliate_end`, `org.project_left`, `project.transfer`), written to roll's audit log by roll-access. A removal or
leave also records `org.lost` naming the org's projects, which ends the person's secrets leases and
shares there and revokes their tokens confined to one they no longer reach, exactly as a group
change does (`group.lost`).

### Groups from an identity provider

200 people shouldn't join one invite at a time. An org's owners link a SCIM group (a roll group
its identity provider keeps, docs/members-v1-1.md, "SCIM `Groups`") to the org, and everyone in it
is a member while the provider keeps them in it, as Okta's group push to app roles does.

- **Linking**: `PUT /v1/orgs/{org}/groups/{group} {role}`, where the role is `member` or `admin`.
  It's never `owner` (400): owners are people, as a project's group roles never hold owner (D10).
  Only an org owner links, unlinks or changes a link (the caller's rules must cover an owner's;
  admins see the list), or roll's operator (never a scoped token of theirs). A person links only
  a group they're in (as D11: otherwise an owner could learn any group's people by linking it),
  and only a SCIM group (400 for roll's own). At most 50 links per org; a link that would take
  the org past 5,000 members is 409 `limit`. `DELETE` unlinks (an owner too).
- **Membership follows the group in its write.** Each SCIM `PUT`/`PATCH`/`DELETE` on a linked
  group, a link made, changed or removed, and roll's own group writes settle the memberships of the
  people they touch in the same `code_sql` write: a person in a linked group is a member (`org.join`),
  and one no linked group holds any more, who wasn't invited, leaves through the org's leave path
  (`org.remove` and `org.lost`, as a removal: their tokens confined to the org's projects are
  revoked and their secrets leases end). Their next request is decided without the org, on every
  node, because the session grant is read live. A person the org or they are at a limit for
  (5,000 members, 100 orgs) is skipped and recorded (`org.join_skipped`), never a SCIM error.
- **A membership keeps its source.** A row holds the role the person has (the highest of their own
  and their linked groups') and their own role apart (`direct`), so the two never clobber each
  other. A group never lowers a direct member's role and never changes a direct owner; when the
  group drops them they keep exactly what they were given. Changing a member's role sets their own
  (a group may keep them higher); accepting an invite while in through a group makes the invite's
  role theirs. A member kept in by a group can't be removed and can't leave (403 `managed`): their
  identity provider takes them out of the group, or an owner unlinks it.
- roll's own admins stay outside SCIM: the provider never reaches an admin (docs/accounts.md,
  "SCIM"), so a group never makes one a member.

### Affiliated organisations

A company makes an org for each of its products because a name in an address has to be unique. Each
stays an org of its own, at its own address, with its own page, people and things; what it adds is a
link to the company's. There's one kind of link, **affiliated**, one level deep, with three switches:

| | what it does | a new org made from Acme | two orgs that exist |
| --- | --- | --- | --- |
| `public` | Rocket's page says "Affiliated with Acme", and Acme's page lists Rocket | off | on |
| `pays` | Acme pays for what Rocket uses, on Acme's plan | on | off |
| `access` | `admins`: Acme's owners and admins have the same role in Rocket. `everyone`: its members are in Rocket too. `none` | `everyone` | `none` |

- **One level.** An org has at most one parent, and one with a parent has none of its own under it. An
  address is never `acme/rocket`. A parent has as many as it likes, on every plan ([Names](#names) says
  how fast they're made).
- **Making one** (`POST /v1/orgs/{org}/affiliated`) is the parent's owners' and admins'. With access on,
  its maker gets no membership of their own: they're in it as what they are in the parent, so leaving
  the company leaves it too.
- **Linking two that exist, or turning something on, takes an owner of each.** `PUT
  /v1/orgs/{org}/affiliated/{other}` does what the caller may do alone at once (somebody who owns both
  does all of it, and turning something off never needs the other side) and puts the rest to the other
  org's owners as an ask (`oaf_…`), mailed to them and waiting in their settings for 7 days. An ask
  holds only what it turns on, so a yes never undoes what was changed since. Whoever asked must still
  be an owner when it's answered. Declined, the same org asks again only once those 7 days are over.
- **Ending it** is either side's owners', alone. Both keep everything they have.
- **Access is a membership**, kept as a linked group's is: every write that changes who is in the parent
  settles the affiliated orgs' memberships in the same transaction, `via` names the org, and somebody
  kept in by it can't be removed there and can't leave (403 `managed`): they leave the parent, or an owner
  turns access off. An invite beside it stands on its own. When access goes and nobody else is left as
  an owner who can sign in, the owner turning it off stays as one; without one it's 409 `last_owner`.
- **Who knows.** What isn't public is told only to people of both orgs and the owners and admins of
  either: somebody invited to Rocket alone isn't told about Acme, on its page, in `via`, on its bill or
  over the API.
- **Who pays** is kept with its dates, so what was used is charged to whoever paid at that time
  (docs/billing.md, "Affiliated organisations"). An org with a plan or an unpaid invoice of its own
  can't be paid for (409 `has_plan`): it cancels that first.
- Deleting either org ends its links.

### Sharing a project

A project, somebody's own or another org's, can be open to everyone in an org while it stays where it is:
`PUT /v1/workspace/projects/{id}/orgs/{org} {role, environments?}`. It's the same project, not a copy: its databases,
apps, buckets and secrets, as far as the role goes.

- **Whose it is doesn't change.** Its owner keeps it and pays for it, whoever in the org uses it. Moving it is the
  transfer below.
- **Who shares it**: an admin of the project who is in the org, never with more than their own role there; nobody
  puts a project in front of an org they aren't in. `viewer`, `developer` or `admin`, never `owner`. An org's own
  project isn't shared with it (409): its people are in by the org's roles.
- **Its people are the org's people, now.** Whoever joins is in on their next request, whoever leaves is out, as with
  the org itself. What they hold another way (a membership, a group, another org) stays.
- **It ends** when an admin of the project takes it back (`DELETE …/orgs/{org}`), when an owner or admin of the org
  takes it out (`DELETE /v1/orgs/{org}/shared/{project}`), when the project moves into that org, when the org is
  deleted, and, for a person's own project, when that person leaves the org. Everyone who was only in through it is out
  at once: their tokens confined to it are revoked, as a group's role being taken away does.
- **Repositories** on its canvas don't come along: who reads code is roll code's (the repo's owner and
  collaborators). A repository is shared with the org by itself, in its settings (docs/code/collaborators.md,
  "With an organisation").
- Everybody in the project sees that it's shared with the org (`GET …/groups`, `source` `org:<id>`), and the org's
  people see it among its projects, with who shared it (`Project.shared_with`).

One thing of a project (a database, without the rest) is shared with another project instead, an org's too:
docs/workspace.md, "Sharing one thing".

Underneath it's a group's role (docs/workspace.md, "Sharing with an org"), so there's no second way to get into a
project.

### Transfer

- **A project into an org**: `POST /v1/workspace/projects/{id}/transfer {org}`, by someone who is
  the project's admin **and** the org's admin, and who may take it from the owner it leaves (403
  otherwise): from another org, an owner or admin of that org too; a person's own project, only
  that person; the operator's, only the operator. Being the project's admin is never enough: its
  owner would lose it. That's asked in the move's own write, of the role they have in that org then,
  and a token or a bot's turn needs `admin` on that org as well (a time-boxed elevation never holds
  it). Its name must be free in the org's namespace, and the org mustn't have any of its resources
  on another of its canvases (409 naming it); a project that moved meanwhile is a 409 too. Members
  and homes stay; the namespace changes in one write. From another org, that org's members get
  `org.lost` for it, as when it moves out.
- **A project out of an org**: `POST /v1/workspace/projects/{id}/transfer {"to": "me"}`, by an
  owner or admin of the org who is the project's admin, to their own namespace, with the same
  checks as moving in (the name free in theirs, none of its resources on another of their
  canvases). In one write they become its owner member, the namespace changes, and every other org
  member who reached it only through the org gets `org.lost` for it (their confined tokens and
  leases end, as a removal does). Its other members stay.
- Either way out of an org, the org has a row of its own (`org.project_left`: the project and where
  it went) beside the project's `project.transfer`.
- **A repo into an org** (or any owner): `POST /v1/code/repos/{owner}/{repo}/transfer {owner}`, by
  someone who manages the owner it leaves and the one it goes to (`admin` on an org's repos through
  its base permission isn't enough). Its name must be free there. The old
  `owner/name` redirects (301 at the API, 308 on the web) to the new one, as a rename does.

### Rename

`PATCH /v1/orgs/{org} {name}` (admin) renames the org and its roll code owner together. The old
name keeps redirecting until someone takes it, which nobody else can for 90 days ([Names](#names)): `GET /v1/orgs/{old}` and
`GET /v1/code/owners/{old}` answer 301 `{redirect: new}`, and every repo `old/…` 301s to
`new/…` (the dashboard's public pages turn these into 308s, as for renamed repos).

### Delete

`DELETE /v1/orgs/{org}` (owner) only when the org is empty: no projects in its namespace and no
repos under its code owner (409 `not_empty` naming what's left). Its members, invites and code
owner (with its tokens) go with it, and its name is kept for whoever deleted it for 90 days ([Names](#names)).

## The billing seam

Billing is docs/billing.md (`crates/roll-billing`). What it keys on:

- **An account** is `(kind, id)`: `("org", "org_…")` for an org, `("person", "usr_…")` for a
  person's own namespace, their "personal org". The operator's namespace is roll's own.
- `roll_workspace::Namespace::of(owner)` turns a project's `owner` into that account
  (`Namespace::Person`, `Namespace::Org`, `Namespace::Operator`), and `Org::kind` says `org`.
- A repo's account is its roll code owner's: kind `org` maps to the org that has that
  `code_owner`, kind `user` to the person whose `code_owner` it is.
- roll's own accounts are free (docs/billing.md, "roll's own accounts"): the org holding roll's
  own names, an org the operator made (`created_by` the operator, its token, or an admin now), and
  an admin's own namespace; rolld's billing directory reads them here on every ask.
- roll code's per-owner billing (`/v1/code/owners/{owner}/billing`) stays as it is; roll-billing
  will move it onto the account (docs/billing.md, "Products that plug in next").

## API

Served by roll-workspace under `/v1/orgs` (and `/v1/org-invites` for the invitee, `/v1/org-names` for a name's proof), always on like
projects. `{org}` is an org's id or its name. Errors are `{error, code?}`. The dashboard's client
is `apps/dashboard/src/lib/orgs-api.ts`: change it and this section together.

```
OrgRole = "owner" | "admin" | "member"
OrgMember = {org, user, handle, email? /* admins only */, role: OrgRole, added_by, added_at, inactive?: true,
             public: boolean /* they show this membership on their public profile */,
             direct: boolean /* invited or the maker, not only through via */, via?: {group, name, role}[]}
OrgGroup = {org, group /* grp_… */, name, source /* scim:… */, role: "member" | "admin", members, added_by, added_at}
OrgInvite = {id /* oin_… */, org, org_name, handle: string | null, email: string | null, role: OrgRole,
             state: "pending", created_by, created_at, expires_at}
```

| route | catalogue | answer |
| --- | --- | --- |
| `GET /v1/orgs` | workspace `read`, list | `Org[]`: the caller's (the operator: every org) |
| `POST /v1/orgs {name, display_name?}` | a person's own | 201 `Org`; 409 taken or `kept_for`, 400 invalid or reserved, 429 `too_fast` |
| `GET /v1/orgs/{org}` | `read` `{org}` | `Org`; 404 to non-members; an old name 301 `{redirect}` |
| `PATCH /v1/orgs/{org} {name?, display_name?, base_repo_permission?, base_project_role?, member_machines?}` | `admin` | `Org` |
| `DELETE /v1/orgs/{org}` | `delete` | 204; 409 `not_empty` |
| `GET /v1/orgs/{org}/members` | `read` | `OrgMember[]` |
| `PATCH /v1/orgs/{org}/members/{user} {role}` | `admin` | `OrgMember`: their own role, a linked group may keep them higher; 403 past your role; 409 `last_owner` |
| `DELETE /v1/orgs/{org}/members/{user}` | `admin` | 204; 403 `managed` while a linked group keeps them; 409 `last_owner` |
| `PATCH /v1/orgs/{org}/members/me {public: boolean}` | `read`, session only | `OrgMember`: the caller's own, shown on their public profile or not; 400 for the operator |
| `DELETE /v1/orgs/{org}/members/me` | `read`, session only | 204: leave; 403 `managed` while a linked group keeps them; 409 `last_owner` |
| `GET /v1/orgs/{org}/invites` | `admin` | `OrgInvite[]` |
| `POST /v1/orgs/{org}/invites {handle | email, role}` | `admin` | 201 `OrgInvite & {url}` |
| `DELETE /v1/orgs/{org}/invites/{invite}` | `admin` | 204 |
| `POST /v1/orgs/{org}/invites/{invite}/resend` | `admin` | 201 `OrgInvite & {url}`: a fresh link, the old one revoked; 403 past your role |
| `GET /v1/orgs/{org}/groups` | `admin` | `OrgGroup[]` |
| `PUT /v1/orgs/{org}/groups/{group} {role}` | `admin`, and an owner's rules | `OrgGroup`; 400 `owner` or not a SCIM group; 403 not an owner, or not in the group; 404 no group; 409 `limit` |
| `DELETE /v1/orgs/{org}/groups/{group}` | `admin`, and an owner's rules | 204; 403 not an owner; 404 not linked |
| `DELETE /v1/orgs/{org}/shared/{project}` | `admin` | 204: the project isn't shared with the org any more; 404 if it wasn't |
| `GET /v1/orgs/{org}/affiliated` | `read` | `{parent: Affiliation \| null, orgs: Affiliation[], asks: Ask[]}`: those the caller may know of; `asks` for its owners and admins |
| `POST /v1/orgs/{org}/affiliated {name, display_name?, public?, pays?, access?}` | `admin` | 201 `Org`; 409 taken or `kept_for`, 429 `too_fast`; unset: `false`, `true`, `everyone` |
| `PUT /v1/orgs/{org}/affiliated/{other} {as?, public?, pays?, access?}` | `admin`, and an owner's rules | `{affiliation: Affiliation \| null, ask: Ask \| null}`. `as`: what `other` is to this org (`parent`, or `child`, the default) where they aren't linked yet; 403 not an owner; 409 `conflict`, `has_plan`, `last_owner` |
| `DELETE /v1/orgs/{org}/affiliated/{other}` | `admin`, and an owner's rules | 204: it ends |
| `POST /v1/orgs/{org}/affiliated/asks/{ask}/accept` | `admin`, and an owner's rules | as `GET …/affiliated` |
| `DELETE /v1/orgs/{org}/affiliated/asks/{ask}` | `admin`, and an owner's rules | 204: declined, or taken back |
| `POST /v1/org-names/{name}/proof` | a person's session only | `{name, domain, dns: {name, value}, proved}`; 404 when the name isn't a well-known one |
| `GET /v1/org-invites` | a person's session only | `OrgInvite[]` for them |
| `POST /v1/org-invites/{invite}/accept` | a person's session only | `OrgMember` |
| `POST /v1/org-invites/{invite}/decline` | a person's session only | 204 |
| `POST /v1/workspace/projects {name, …, org?}` | a person's own | 201 `Project` in the org's namespace (org admin) |
| `PUT /v1/workspace/projects/{id}/orgs/{org} {role, environments?}` | workspace `admin` on the project | `GroupRole`; 403 past your role; 404 an org you aren't in; 409 the org's own project |
| `DELETE /v1/workspace/projects/{id}/orgs/{org}` | workspace `admin` on the project | 204 |
| `POST /v1/workspace/projects/{id}/transfer {org}` | workspace `admin` on the project | `Project` (org admin too, and who may take it from its owner: "Transfer") |
| `POST /v1/workspace/projects/{id}/transfer {"to": "me"}` | workspace `admin` on the project | `Project` in the caller's namespace (org admin too; a person only) |
| `POST /v1/code/repos/{owner}/{repo}/transfer {owner}` | code `admin` on the repo | `Repo` (manages its owner and the target) |

A project's `owner` is `org_…` for an org's. `GET /v1/workspace/projects` lists the org's projects
for its members, with their role there.

### CLI

```
roll org list | create NAME [--display-name N] | show ORG
roll org set ORG [--name NEW] [--base-repo read] [--base-project viewer] [--member-machines on|off] [--display-name N]
roll org delete ORG
roll org members ORG | invite ORG (HANDLE | EMAIL) [--role member] | set-role ORG USER --role ROLE
roll org remove ORG USER | leave ORG | invites ORG | revoke-invite ORG INVITE
roll org share PROJECT ORG [--role developer] [--env dev,staging] | unshare PROJECT ORG
roll org transfer-project PROJECT ORG | transfer-repo OWNER/REPO ORG
roll org affiliated ORG | affiliate ORG OTHER [--new | --under] [--public on|off] [--pays on|off] [--access none|admins|everyone]
roll org accept-affiliation ORG ASK | unaffiliate ORG OTHER
```

Accepting an invite is the person's session's: `roll org accept INVITE` only prints the dashboard's
link for it.

### MCP

`workspace_list_orgs`, `workspace_get_org`, `workspace_list_org_members` and
`workspace_list_affiliated_orgs` (read), `workspace_share_project` and `workspace_unshare_project`. The rest are a
person's calls (`crates/roll-mcp/src/no-tool.txt`).

## Tables

In the workspace database:

```sql
orgs(id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, display_name TEXT NOT NULL,
     code_owner TEXT, base_repo TEXT NOT NULL DEFAULT 'read', base_project TEXT NOT NULL DEFAULT 'viewer',
     created_by TEXT NOT NULL, created_at INTEGER NOT NULL, member_machines INTEGER NOT NULL DEFAULT 1);
org_names(name TEXT PRIMARY KEY, org_id TEXT NOT NULL);       -- old names, for redirects
org_name_holds(name TEXT PRIMARY KEY, org_id, person, until); -- names given up, kept for the org or whoever deleted it
org_name_pace(person TEXT PRIMARY KEY, at INTEGER);           -- when a person's new names are made up for
org_name_use(org_id TEXT PRIMARY KEY, looked_at, used, empty_since, told_at); -- whether anything is in it, for its name
org_name_proofs(name, person, value, checked_at, proved_at, PRIMARY KEY (name, person)); -- a well-known name's TXT record
org_members(org_id, user_id, role, added_by, added_at, public INTEGER NOT NULL DEFAULT 0, direct,
            PRIMARY KEY (org_id, user_id));
  -- direct: NULL when it's role (invited, or the maker), 'none' when only linked groups hold them
org_groups(org_id, group_id, role, added_by, added_at, PRIMARY KEY (org_id, group_id));
org_affiliations(child_id TEXT PRIMARY KEY, parent_id, public, pays, access, created_by, created_at);
org_affiliation_asks(id, parent_id, child_id, asked_by, public, pays, access, state, created_by, created_at, expires_at);
org_payers(org_id, since, payer_id, until, PRIMARY KEY (org_id, since));   -- who paid, and when
org_invites(id, org_id, token_hash UNIQUE, user_id, email, role, state, created_by, created_at,
            expires_at, used_by, used_at);
```

roll code keeps an owner's old names in `owner_redirects(name_lower, owner_id)`.

## Deferred

- **Teams**: groups of an org's members with roles on its repos and projects (members-v1-1.md's
  groups are the model).
- **SSO for an org**: roll accounts' SSO connections are server-wide today. SCIM for an org is its
  linked groups ([Groups from an identity provider](#groups-from-an-identity-provider)): a
  connection's groups are linked, not the connection itself.
- **Billing**: plans and invoices are docs/billing.md; seats aren't planned.
- Members' per-repo permissions.
- **Affiliated orgs** share no bots, AI keys or GitHub connection: each has its own.
- A base permission lowered doesn't end secrets leases at once (a removal does, through `org.lost`);
  the next request already sees the lower role.
- A person's own `rlc_` code tokens don't carry their orgs; their roll tokens do.
- Deleting an org leaves its code owner's review apps, host connections and billing rows; it
  refuses while repos remain, so those are empty in practice.
- The CLI has no `resend`, move-out or group link command yet; the API and the dashboard do all three.

## In the dashboard

- **The org's page** (`/<org>`, public): its members see Projects and People (members with their
  roles; Leave on their own row); its owners and admins see Settings: the profile, Members (roles
  up to the viewer's own, `coversOrgRole`; "via" names a member's linked groups, and such a member
  has no Remove), Invitations (by handle or email; resend, revoke), Groups from your identity
  provider (owners link a SCIM group they're in as member or admin, change its role, unlink it;
  admins see the list), Affiliated organisations (`components/owner/affiliated.tsx`, `#affiliated`: a list whose
  rows open to the three switches, a new one, linking one that exists, and what was asked either way), Base
  permissions (with Members' own machines), Rename (the page 308s from the old name) and, for owners, Delete (typed, refused
  while it holds anything). `lib/orgs-seam.ts` decides the tabs; `GET /v1/code`'s `caller.orgs`
  says what a person reaches of each org's owner, so repo pages show their actions too.
- **Making one** asks for a name and nothing else, in a sheet (`components/orgs/org-sheet.tsx`): from the "+" over
  the sidebar's spaces (its own row for somebody in no org yet), the account menu, and the list of all spaces.
  Its address comes from the name, checked as it's typed (`GET /v1/code/names/{name}`), and is asked for only where
  that one is taken. Then the same sheet has its people, to invite the first ones, over its new space.
  `/dashboard/orgs/new` is the same form on a page, for public pages' links and ⌘K. Somebody who manages an org
  may affiliate the new one with it there.
- **Looking after one**: that sheet again (invites, people and their roles), from its space's menu, the account menu,
  the list of all spaces and the line on Home that says whose it is. It names the orgs it's affiliated with. "All settings" goes to the org's page.
- **Accepting**: an invite's link is `/dashboard/invites?org_invite=…`; the page also lists the person's
  pending org invites to accept or decline by id.
- **Desks** (docs/desks.md): each org a person is in has a desk of its own, beside one for their own things,
  and they make others with any orgs, projects and bots on them. The desk scopes the sidebar, Home and Code's
  repositories, and the app's context (`lib/org-scope.ts`: whose billing shows, where a new project goes)
  follows it.
- **Owner pickers**: New project always asks whose it is: you, an org you own or administer, or
  a new organisation made with it (named and checked in the dialog, made before the project, so
  the project and its bill are the org's from the start), starting from the
  context it was opened in; it then opens in its owner's context. New repository offers you and
  the orgs you own or administer. A repo's settings (Transfer) and a project's settings (Move to
  an organisation) move one in, and an org's project's settings move it out to the owner or admin
  who takes it ("Move to me"); either move offers to take the project's roll repositories under the
  namespace it leaves along (each a repo transfer, placed on the canvas by its new name). The
  pickers and role menus are the dashboard's own select (`components/agents/ui/select.tsx`).
- **Shortcuts**: in their own context a person sees what they pinned from their orgs (an org's
  project from its top bar, a resource from its sheet's menu), each with the org's name and mark;
  the org's roles still decide everything about them, and leaving the org drops them
  (docs/workspace.md, "Shortcuts").
- **Billing**: the org's settings link its billing page, `/dashboard/orgs/<org>/billing` (docs/billing.md,
  "The dashboard").
