# Project members and roles (design)

Status: **v1 built** (workspace and secrets; [Phasing](#phasing), and [What v1 leaves out](#what-v1-leaves-out)),
and v1.1's member products: previews, search, the MCP gateway's upstreams, Postgres, Redis and roll apps.
This is roll secrets' long-standing gap R1 (docs/secrets-next.md, "Next"), and it covers every product
whose resources sit on a workspace project. Before it, a person reached only the projects they
made, and a team shared only through the operator or through tokens. This document is the plan
for people sharing a project, each with a role. v1 takes option (a) of every open decision
([Open decisions](#open-decisions)); each is one constant in `roll_auth::roles::decisions`.

Where v1 differs from the plan below: the roles' templates live in `crates/roll-auth/src/roles.rs`
(not roll-access), so the workspace checks "nobody grants more than they hold" without depending on
roll-access; roll-access builds the session grant from them (`Access::session_grant`). An invite's
link is `<web>/dashboard/invites?token=…` (no new top-level route).

The one rule behind the whole design: **a member's session becomes a roll-access grant**. The
grant is built from the member's role, on every request, and it goes through the one evaluator
(docs/permissions.md). roll-workspace stores who is a member. roll-access turns membership into
rules and decides. Products never check a role: they see a `roll_auth::Grant`, as they already do
for tokens. There is no second permission system.

## What others do, and what roll takes

| product | model | what roll takes |
| --- | --- | --- |
| Infisical | org roles (admin, member, no access) and project roles (admin, member, viewer, no access); custom roles on Enterprise, with conditions on environment and secret path; additional privileges per member, permanent or temporary; groups get project roles; SCIM | four built-in project roles; per-environment narrowing in v1; custom roles, groups and SCIM groups later; temporary access through roll-access's `ask` and remembered approvals, which already exist |
| Doppler | workplace roles (owner, admin, collaborator); project roles (viewer, collaborator, admin, none), each assigned **per environment**; workplace admins see every project; groups get project roles; custom roles; roles add up (most permissive union) | a role applies to the environments the assignment names; roles add up; admins of the whole server (roll's admin accounts) keep seeing everything |
| Vault | namespaces as tenants, each with its own policies, identity groups and delegated namespace admins; policies are path rules | a project is the tenant; a role is a set of rules, not code; a project admin manages the project but nothing server-wide (the deployment key, sinks, policy stay the operator's) |
| 1Password Business | vault permissions (view, create, edit, archive, delete items, view and copy passwords, item history, import, **manage vault**); groups; managing a vault doesn't show its items; admins aren't in a vault's contents unless added | managing members and seeing values are separate actions (`admin` vs `reveal`), and whether a project admin reveals production by default is an explicit decision ([D4](#open-decisions)) |

What none of them combine, and roll does: a role is just rules in the same model a scoped token
uses. So a person's own token, an MCP client they connect, and their session all reach exactly
what the role allows, decided in one place. A member also can never give a token more than their
role.

## The model

### Membership

A membership is **person × project × role**, with an optional list of environments the role is
narrowed to:

```ts
type Member = {
  project: string;            // prj_…
  user: string;               // usr_…
  handle: string;             // shown to every member
  email?: string;             // shown to the project's admins and owners only
  role: "viewer" | "developer" | "admin" | "owner";
  environments: string[] | null; // developer only: where the role applies in full; null = the default (D3)
  added_by: string;           // usr_… or "operator"
  added_at: number;
};
```

- A person has at most one membership per project. A second role is a change of role, not a
  second row. Doppler's several roles per environment come down to "developer in these
  environments, viewer elsewhere", which is one row with `environments`.
- `environments` uses roll-access's environment entries (`staging`, `pv-*`). It narrows only the
  actions a developer has beyond viewer's. Outside the listed environments, a developer is a
  viewer.
- A project holds at most 500 members, and a person is a member of at most 1,000 projects. Each
  membership is a few rules, so a session's grant stays small (see [Evaluation](#evaluation)).
- An org's project (docs/orgs.md) adds the org's roles: its owners and admins are admins there,
  its members have the org's base project role, and a person's session grant is the most each
  path gives them (their own role, their groups', their org's). An org membership is itself a
  rule on the org's id, so the gate decides `/v1/orgs/{org}` as it decides a project's routes.
- A project's repos are the repo owner's to decide, never the project's: placing an org's repo
  (`roll/roll`) on a project gives no member anything in it. What a member's own machines do with
  it is the org's setting **Members' own machines** (`member_machines`, in the org's settings under
  Base permissions, default on; docs/orgs.md): on, a member's laptop or sandbox clones the repo and
  publishes to it as far as that member reaches it (docs/code/agents.md, "Agents in roll code");
  off, only the org's own machines do.

### Built-in roles

Each role is a fixed template of `roll_auth::scope` rules over one project, written in
`crates/roll-auth/src/roles.rs`. `P` stands for the project, and `{project: P}` is the selector
on every rule. "Member products" are the products whose routes are open to members
([Phasing](#phasing)).

| role | workspace (the project itself) | each member product | managing members |
| --- | --- | --- | --- |
| `viewer` | read | read: names, metadata, history, never a value or a credential | sees the member list (handles and roles) |
| `developer` | read, and moving its cards on the canvas (`write` on its part `canvas`: never adding one, taking one off or renaming anything) | viewer's, plus `write` and `reveal`, in its environments (D3); never `delete`, `deploy` or `admin` | as viewer |
| `admin` | read, write | every action in every environment: `read`, `write`, `delete`, `reveal`, `deploy`, `admin` | invites, changes roles up to `admin`, removes non-owners |
| `owner` | read, write, delete | as admin | as admin, plus owners: makes, demotes and removes owners, deletes the project |

What each action means in each product is the catalogue's (docs/permissions.md, "Actions").
Concretely, for roll secrets:

| | viewer | developer | admin and owner |
| --- | --- | --- | --- |
| names, versions, history, audit log | yes | yes | yes |
| values (`reveal`) | no (D2) | in its environments (D3) | everywhere (D4) |
| set, change, rollback (unless it deletes a key or brings a link back), promote into | no | in its environments; a protected environment opens a change request | yes |
| delete secrets, environments | no | no | yes |
| protection, approvals, syncs, links, tokens, identities, sinks, purge | no | no | yes |
| review a change request | no | no | yes, or when named as an approver |

For the MCP gateway's upstreams at home in the project (product `mcp`, docs/mcp.md "In a
project"), a call of a tool is the action it was pinned with, and an upstream has no environments
and no values a role reveals:

| | viewer | developer | admin and owner |
| --- | --- | --- | --- |
| list them, read one, call its read-only tools | yes | yes | yes |
| call its tools that write | no | yes | yes |
| call its tools that delete; register, review, curate, limit, remove; who is connected | no | no | yes |

For Redis (product `redis`), a database is the resource. It has no environments: it's protected
or not as a whole, by its own mark (`protected`, set on create or by an admin's `PATCH`).
Databases made before members reached Redis are protected until an admin opens them; a new one
isn't, unless its create asks; a branch never is, and is at home in its parent's project (rolld's
`on_branch` hook; one that can't be is undone). A database counts for a project only when it's at
home there ([The canvas rule](#the-canvas-rule)), on an operator's project too, whose canvas
otherwise counts whole: a person's grant reads a database's project from its home alone, as an
MCP upstream's (`roll_access` `DATABASES`). One made with `X-Roll-Project` is at home at once.
`GET /v1/redis` answers a member what's theirs to know, not the deployment's storage or how many
databases (every tenant's) are loaded.

| | viewer | developer | admin and owner |
| --- | --- | --- | --- |
| list them, read one (settings, replicas, usage), read-only commands | yes | yes | yes |
| its URL, password or REST token (`reveal`) | no | while it isn't protected | yes |
| make one in the project (unprotected); writes; branches, replicas, unload, settings | no | while it isn't protected | yes |
| make one protected, or change the mark | no | no | yes |
| delete it or a replica; restore in place; flushes and scripts | no | no | yes |
| the server's commands (`CONFIG`, `ACL`, `CLIENT`, …); a new password | no | no | yes |

roll sqlite and roll mysql (products `sqlite`, `mysql`) are as Redis: the same table, with a new
database's token or first user shown to whoever may reveal, and making or revoking a token, or a
new password, as the table says of those.

For Postgres (product `postgres`; a roll Postgres project is the resource, at home in a workspace
project as a Redis database is), a developer is a viewer for now: Postgres has no protection mark
of its own yet (its thread is still building the product), so nothing tells a production database
from another, and every one is its project's admins' to change. A viewer and a developer list and
read databases (branches, usage, history), never a connection string; an admin or owner makes,
writes, reveals, branches and deletes. Members' read-only SQL is held for now
(`roles::decisions::MEMBERS_READ_ONLY_SQL`, a 403 saying why): its role reads with
`pg_read_all_data`, which reads subscriptions' and foreign servers' passwords, `pg_authid`'s
verifiers and others' SQL in `pg_stat_activity` too, until fix/pg-readonly-no-secrets is on main. When Postgres has a mark, it joins
Redis's table above (`roles::READ_ONLY_FOR_DEVELOPERS` and `WHOLE` in `roll-auth`).

A person who isn't roll's admin never holds a project's superuser, whatever their role or token
(`pg-control`'s `api::superuser`): an admin's write SQL runs as the branch's own role
(`SqlAs::AppOwner`, as on roll's hosted fleet), and the answers they get carry no superuser login
or password (`tenant_superuser: false` for them, and in a branch's answer), on a self-hosted rolld
too. On a project in a workspace project (its home, any canvas it's on, or a roll apps service's
link; in doubt, yes: rolld's `workspace::postgres_homed`) the operator's and roll admins' SQL runs
as the branch's own role as well, and roll's own SQL there (a roll secrets role link's roles) runs
in process as `SqlAs::Internal`, never through the console's route: a project admin holds the owner role, which could plant what the
superuser would run (docs/permissions.md, "Postgres SQL", revised 2026-12-18).

For roll apps' services (product `apps`), an environment is the resource's environment.
`production` is protected; a preview never is; any other environment is protected while it has no
data of its own and the service links a resource with data, because production's links reach it
then (its `DATABASE_URL` is production's). One function decides it (`Store::env_protected`,
`Apps::env_protected`), asked by rolld's resolver and by apps' own second checks alike, so a
developer works in previews and in environments with data of their own (`data: "branch"`, a new
environment's default: a copy of production's, masked and subset as the project's previews are,
and protected until each branch is made and masked; sharing production's is production's check,
docs/apps/README.md "An environment's own data"). An environment not made yet is judged as one without data of its own,
so on a service that links data a developer's rules don't make one. A service itself (its settings, its links, a deploy hook: what production runs at its
next deploy) is protected once it has a production environment. A copy of variables
(`copy_from`, `variables_from`) is a reveal where they come from, judged by that environment's
own protection (roll-access's `copy_outcome`, and apps' own second check of every grant). What a
person deployed gets an environment's variables only while they may deploy it now, in the one
case where that changes: an environment that became protected after a developer deployed it (a
link made production's credentials reach it) is held (`held_why`: "needs an admin to redeploy
after a link made this environment protected"), and an admin's redeploy lifts it
(`Apps::maker_deploys`). The hold keeps the instances already running and starts none: a
restart or a takeover keeps them, made of none of the environment's variables. A deployment
records whether its environment was protected when its person made it (`protected_at_deploy`),
and one that already was is never held: production deployed by an admin who was demoted since
goes on. Nor is one held because roll can't tell right now (`Apps::maker_deploys` answers
`unavailable`): what runs is kept, nothing else starts, and it's asked again
(docs/apps/README.md, "Variables that can't be read"). What apps
keeps per project (notifications, the status page, limits, signing, domains) is its admins'.

| | viewer | developer | admin and owner |
| --- | --- | --- | --- |
| services, environments, deploys, logs, metrics, activity | yes | yes | yes |
| an environment's values, a deploy's source and image (`reveal`) | no | in an environment that isn't protected | yes |
| a shell, exec, files or a tunnel into an instance (`admin`) | no | no | yes |
| deploy, roll back, change variables and settings of an environment | no | in an environment that isn't protected (a deploy there is `write`) | yes |
| a service's settings and links | no | while it has no production | yes |
| deploy, roll back or promote to production (`deploy`) | no | no | yes |
| make a service (it deploys production at once), delete one, move or transfer it | no | no | yes |
| the project's notifications, status page, limits, signing, domains | read | read | yes |

roll apps' own rules stay on top: what changes production's code or reads its values also asks a
fresh session and `reveal` on production (docs/apps/README.md, "Permissions and MCP").

**Why this matrix.** It's the secrets one applied to things that run: a viewer looks (a team's
reviewers, support), a developer builds and ships everywhere but production, and production and
anything that destroys or hands out power stay with the project's admins. A developer makes a
Redis database in the project (bots asked to "add Redis" need it) because a new one is unprotected,
costs nothing idle, and only an admin deletes it; they can't make a service, because a service
deploys production when it's made. A viewer reads data with read-only commands as search's
viewers search an index (looking is the role's job), but never a credential, which would take the data out
of roll unaudited. A protected database is production's: a developer reads it and gets nothing
that writes to it, the way secrets keeps production's values from them; an admin opens it, or a
developer asks for a time-boxed elevation ([members-v1-1.md](members-v1-1.md)). Until Postgres can
say which database is production's, every one is treated so. A developer's environments, when
their membership names some, narrow apps; a database has none, so they reach the unprotected ones
as with the default.

A membership has one role, so nothing adds up inside a project. The operator and roll's admin
accounts (docs/accounts.md, `admin`) stay the operator everywhere, whatever their membership says
([D9](#open-decisions)).

**Granting never reaches past the granter.** An admin can't make an owner, because the owner
role's rules aren't covered by an admin's (`Rule::covers`). This is the same rule that keeps a
token from making a wider token. Nobody writes a special case for "only owners make owners": it
falls out of the comparison.

### Per-environment narrowing

v1 narrows only the developer role, through `environments`. The default, when `environments` is
null, is decision D3. The recommended default is every environment that isn't protected. For that,
a rule needs one new field:

```ts
type Rule = { …; unprotected?: true }; // only resources whose environment the product says isn't protected
```

The product's resolver sets `Resource.protected` beside `Resource.environment`:

- secrets: an environment with a protection policy (a new project's `production` starts with one,
  `approvals: 0`);
- apps: `production`;
- previews: never protected;
- Redis: a database has no environments, and is protected as a whole when it says so
  (`protected`: set on create or by an admin's `PATCH`; databases made before members are, until
  an admin opens them; a branch never is), through `Resolvers::protected_whole`. A create whose
  product makes the resource unprotected (`Row::makes_unprotected`) is one such resource for an
  `unprotected` rule, so a developer makes a database; one that asks `"protected": true` is
  `admin`. Postgres has no mark yet: its developers read only;
- apps: `production`, and any other environment without data of its own on a service that links
  a resource with data (`Apps::env_protected`); a service as a whole once it has a `production`;
- search: a cluster has no environments, and is protected as a whole when it says so
  (`protected`: set on create or by an admin's `PATCH`; clusters made before members are, until an
  admin opens them; a new branch never is, and can't be made so), through
  `Resolvers::protected_whole`.

A resource whose protection isn't known never matches an `unprotected` rule, and neither does an
environment named `production`, whatever its product says (`roll_auth::scope::PRODUCTION`): a
project made before production started protected still keeps it out of every developer's default.
Health says so for such a project (`production_unprotected`), and the dashboard's invite sheet
lists the environments a developer will reach. The field only
narrows, so a token can carry it too (a CI token for every environment except protected ones).

### Custom roles and groups

Neither is in v1. Groups are built in v1.1 ([members-v1-1.md](members-v1-1.md), phase 1, with SCIM
groups), and custom roles come later:

- **Custom roles** (Infisical Enterprise, Doppler): a role becomes a row of rules in roll-access,
  named per project or per server. The evaluation doesn't change: a membership names a role, and
  the role names rules. v1 keeps the role as a name looked up in `roles.rs`, so moving it to a
  table changes no caller.
- **Groups**: a group is a set of people with a role on a project, and a person's grant is the
  union of their own role and their groups' roles (Doppler and Infisical both union them). Groups
  come with SCIM groups. Today roll-accounts' SCIM is users only (docs/accounts.md, "SCIM"), and a
  group pushed by a company's provider is the reason to have them.

## Where it lives and who decides

| piece | where | what it does |
| --- | --- | --- |
| memberships, invites, homes | `crates/roll-workspace` | stores them; every read-then-write is one `code_sql` write |
| roles' rules | `crates/roll-auth/src/roles.rs` | turns a membership into `scope::Rule`s |
| a session's grant | `crates/roll-access` (`Access::session_grant`) | on every request, the person's memberships as a `Grant` of kind `session` |
| the decision | `roll_access::evaluate` | the same evaluator, catalogue and rules as for tokens |
| who is signed in | `roll_auth::SignedIn` | unchanged: who it is, admin or not, the session |

### Evaluation

On a request with a non-admin person's full session, on a member product's route, rolld's gate
(`roll_auth::check`) does what it does for a token today:

1. It resolves the session (unchanged) and puts `SignedIn` on the request.
2. It asks the authorizer for the session's grant: `Authorizer::handle_session(req, signed_in,
   next)`. roll-access reads the person's memberships from roll-workspace (one indexed read by
   `user_id`, never cached) and builds the grant from them:

   ```rust
   Grant { id: <session id ses_…>, name: "session", kind: GrantKind::Session,
           scope: <roles' rules for every membership>, user: Some(usr_…), ask_otherwise: false }
   ```
3. The evaluator decides the route exactly as for a token: the catalogue row, the resource, the
   rules, allow or deny. Lists are filtered and creates are placed in `X-Roll-Project`'s project.
   On allow, the request goes on as the operator's, narrowed: `Operator` plus `Grant` plus
   `SignedIn`, as a token's does today.
4. Routes of products that aren't member products yet answer 403 `operator_only`, as now.

A person's own token (`rlt_`, `rlo_`) is evaluated as now, and then also against the session grant
built at that moment. So it reaches what both allow (`Within`, generalised), in what it's answered
too: a list holds the items both reach, and a credential shows only where both `reveal` it. Remove
someone, and every token of theirs stops reaching the project on its next request, without a
revocation.

**A canvas proves nothing here either.** For a person's grant (session or token), a `{project: P}`
selector matches a resource only when the resource is on P's canvas **and**
`Workspace::trusts(P, kind, ref)`. Otherwise an admin of P could drop a stranger's database on P's
canvas and gain `admin` on it. The operator's tokens keep today's meaning. See
[The canvas rule](#the-canvas-rule).

### `SignedIn` and products

- `SignedIn` gains nothing. Who it is stays there, and what they may do is the `Grant` beside it.
  A product that needs a second check inside one request asks `Grant::allows`, as for tokens.
- `GrantKind::Session` tells products and the audit log that the principal is the person
  (`usr_…`), not a token. It is never listed in `/v1/access/tokens`, and it can't be revoked
  there: ending a session or removing a membership ends it.
- An approval (`ask`) never applies to a session grant (`ask_otherwise: false`, and roles only
  `allow`). A person asking for more is an elevation (v1.1, [members-v1-1.md](members-v1-1.md)).

## What changes for each product

Each product does only what's listed. None of them reads a role.

| product | v1 change |
| --- | --- |
| **workspace** | `Scope::Owner(user)` becomes `Scope::Member(user)`: lists and reads cover every project the person is a member of. The project routes go through the evaluator for sessions, so its catalogue rows decide (read, write, delete as in the role table). Placing a resource keeps permissions.md's rule: `write` on the project **and** `admin`, allowed outright, on the resource where it is now. For a person that means admin through another project that trusts it, or `Owners` saying it's theirs (their repo, their cluster). New: members, invites and homes ([Tables](#tables)). |
| **secrets** | `OwnProjects` is deleted. A person's caller is `GrantGrants(session grant)`. `GrantGrants::sees(project)` answers whether any rule names the project, so a non-member's project stays a 404. `Within(token, own_projects)` becomes `Within(token, session grant)`. `maker_reaches` asks whether the maker can sign in and their session grant **now** allows what the made thing does on the project (an identity's or sync's action), instead of "owns it". Protected environments: `approvers` may name `role:admin` and `role:owner` beside principals, and an empty list stays "anyone with `admin` there". Approvals are counted **as they are when applied**, so an approver who was removed or demoted no longer counts. Reach (`…/reach`) lists the members whose role reveals the folder (`people`, decided by their session grant as their requests are), their OAuth clients (`clients`), and who read it lately and no longer may (`knew`). |
| **code** | None in v1. Membership doesn't give access to a repo: roll code keeps its owners, orgs and tokens (`Product` routes, its own checks). Only trust changes: a project stands for a repo when `Owners` says the repo is one of the project's **owners'** (their roll code owner, or an org they manage), instead of the project creator's. |
| **previews** | Member routes (v1.1, built): `/v1/previews` is a person's route, roll-access knows a preview's project (`Resolvers::project_fn`) and that its environment, `preview`, is never protected (`protected_fn`, asked for a row's fixed environment too), so the catalogue's actions decide by role (viewer reads, developer reveals and writes, admin opens shells and manages rules). Previews drops a session's grant before its handlers, which see the person. Previews get project secrets through `counts_for_repo` → `trusts`, which changes only as code's does. |
| **apps** | Member routes (built): `/v1/apps` is a person's route (rolld's `RULES`: its services, projects and transfers; `/v1/apps` itself and its event feed, which span every service, its deployment-wide `health`, previews' `views`, the GitHub App's installations, plans, imports and SSH stay the operator's). A service is in the project apps keeps it in (`Resolvers::project_fn`, `services.project`), never where a canvas says. Its resolver says `production` is protected, and a service as a whole once it has one (`protected_whole`), so the catalogue's actions decide by role (the table above). Production deploys are `deploy` (admin and owner only). Apps still adds no token or scope checks of its own; its rules for production (a fresh session, `reveal` there) stay on top. |
| **postgres**, **redis** | Member routes (built): `/v1/projects`, `/v1/endpoints` and `/v1/redis` are a person's routes. A database counts for a project only through `Workspace::trusts` (its home, set when it's made with `X-Roll-Project`, or one of the project's owners'), so a stranger's database dropped on a canvas is a 404 to every member. A person's grant reads a database's project from its home alone, so an operator's canvas gives nothing. A Redis database has a `protected` mark (`Resolvers::protected_whole`) and its branches are at home in its parent's project; Postgres has none yet, so its developers read only, and members' read-only SQL is held. A create naming no project is refused to a person (a database is a project's, never a person's). Postgres never gives a person who isn't roll's admin the superuser (above). |
| **search** | Member routes (v1.1, built): `/v1/search` goes through the evaluator for a person's session and their tokens, so the catalogue's actions decide by role in the cluster's project (viewer reads; developer also writes and makes `read` and `append` keys on a cluster that isn't protected, and only reads one that is (`Resolvers::protected_whole`); admin and owner manage: settings, the console, `data` and `admin` keys, the admin password, remotes, deletes, creates in the project). A cluster counts for a project only through `Workspace::trusts` (`Access::resource_as` drops canvas projects that don't trust it, for every person's grant on a member product), so a stranger's cluster dropped on the canvas is a 404 to every member. A cluster's `owner` stays a source of trust: a person's grant reaches their own clusters with every action (`Resolvers::owned_fn`), and a create naming no project is still their own (`catalog::PERSON_OWN_UNPLACED`). A create with `X-Roll-Project` gets that project as its home and no owner (it's the project's; `made_by` only counts it toward its maker's caps), and a branch takes its parent's home (only that: a create naming another project is a 400, and a branch that can't be homed there isn't made, 503). A developer's keys are `read` and `append` (a `data` key deletes indices: `delete`). search narrows lists with the gate's decision (`roll_auth::Reach`). Linking two clusters takes administering both, and a link works only while its maker still may administer the target (`Access::person_reaches`). A person's token is held within their session on every create but their own (previews' creates as well), and on what a request lends (a branch's parent). A home hands a person's cluster to the project (`Workspace::on_homed`, a restored home too), canvases and homes keep a cluster by its id (`Owners::canonical`), and a project home to live clusters can't be deleted. A search link names a cluster by its id. |
| **mcp** | Member routes: `/v1/mcp/upstreams` goes through the evaluator for a person's session and their tokens. An upstream registered with `project` is at home in it (kind `mcp_upstream`, set by the gateway, never by a canvas: `Access::resource_as` puts an upstream only in its home), so the catalogue's actions decide by role there (the table above). A registration naming `project` needs `admin` there; one naming none is the operator's. The deployment's upstreams are as they were: a person's session gets its own rule for every deployment-wide `oauth` upstream (`read`, `write`, `delete`; `Access::own_rule`), and a deployment-wide `shared` one is a 404 to a person. One registered in a project never becomes the deployment's while its project is deleted. |
| **storage** | None in v1. Storage's people are IAM users with console sessions (its own evaluator). A bucket on a project's canvas counts for the project's secrets only through its home. Mapping project roles onto IAM is later, and so is [what has to be so first](storage/architecture.md#before-storage-opens-to-people-not-built). |
| **streams, NoSQL, queues, tasks** | Later, one product at a time. Each needs its creates placed in a project (a `Create` row with `place`) and its resolver to find the project, and then it joins the member products. This replaces accounts' "Phase 2: per-user separation": a resource belongs to the project it was made in, not to a person. |

## The canvas rule

"A canvas proves nothing about who owns what's on it" stays true. Membership adds people to a
project. It doesn't make anything on the canvas the project's. `Workspace::trusts(project, kind,
ref)` answers yes when:

1. the project is the operator's (`owner` empty), as now; or
2. the resource's **home** is this project: it was made through this project (a create the
   evaluator placed with `X-Roll-Project`), or someone set it there who may: the operator, or a
   person whose own it is (`Owners`). Only kinds whose ids are never given out again have homes
   (`HOME_KINDS`); or
3. `Owners` says the resource is one of the project's **owners'** (role `owner`): their repos and
   their search clusters (`Owners::owns`). The person who made the project also counts as before
   members (`Owners::trusts`: everything, when they're an admin account); an admin account added
   as an owner later adds only what's its own.

A resource has at most one home (`homes`, keyed by kind and ref). Moving it to another project's
canvas doesn't move its home. Moving a home away from a project takes being that project's admin
too, in one write.

What this means for members:

- Members get rights on a resource only where the project trusts it (see
  [Evaluation](#evaluation)). A resource dropped on the canvas without a home shows as **not
  trusted**, with the reason, and no role reaches it through this project.
- One thing another project [shares with this one](workspace.md#sharing-one-thing) is reached by its
  id alone, as far as it's shared (`roles::shared_rules`). The project still doesn't trust it: no
  secret, app or repository here counts on it.
- A project's secrets reach a repo's checks and previews (`counts_for_repo`) only for repos the
  project trusts. Adding a member never widens that. Adding an owner can, because their repos now
  count. That's why only owners make owners.
- Removing the last owner whose repo made a repo trusted stops that repo counting at once. Health
  reports it as a finding, not as silence.

## Lifecycle

### Invite and accept

1. A project admin or owner invites an email with a role (and `environments`):
   `POST …/projects/{id}/invites`. This needs `admin` on the project's workspace resource, and the
   role must be covered by the inviter's own grant. roll mails a link
   `<web>/dashboard/invites?token=rlv_…` (checksummed, so leak scanning knows it; the page takes it
   out of the address bar). The token is shown once, stored hashed, and expires after 7 days.
2. An address without a roll account also needs an account. The default (D5) is that the invite
   waits for an operator or admin, because only an admin gives someone new an account (docs/accounts.md, "Who can sign in" and "The beta"). Once
   approved, one link creates the account and accepts the project invite.
3. The invited person signs in and **accepts** or declines (`POST /v1/workspace/invites/{invite}/accept`,
   by the invite's id from their own list, `GET /v1/workspace/invites`, or by the link's token). This
   takes a session only, never a token. Whether the signed-in address is the invite's is checked
   first: somebody else's invite is the same 404 as none. Until it's accepted, nobody else sees the person in the member list, so an invite
   can't be used to look up who has an account.
4. The answer to an invite never says whether the address has an account (as accounts' email
   start doesn't).

### Change a role

`PATCH …/members/{user} {role?, environments?}` needs `admin`, and both the old and the new role
must be covered by the caller's grant. So an admin can't change an owner. It takes effect on the
person's next request, because nothing is cached.

### Remove, and leave

`DELETE …/members/{user}` (admin; an owner needs an owner) or `DELETE …/members/me` (any member
leaving, from their signed-in session: a token gets 403 `needs_session`) does three things in one
workspace write:

- deletes the membership;
- refuses with 409 `last_owner` when it would leave no owner who can sign in;
- records the audit row and promises the removal event in the same transaction (the outbox).

After the write, it acts on what the person made:

| what | what happens | how |
| --- | --- | --- |
| their session and tokens | stop reaching the project on the next request | the session grant no longer has the project; `Within` intersects every token with it |
| tokens confined to the project | revoked, why "removed from project X", one audit row each | `Access::revoke_many` with the ids `confined_to(project)` finds (D7); tokens reaching other projects only narrow |
| workload identities they made | logins refused, or narrowed after a demotion | `maker_reaches` checks the identity's whole rule against their session now; the token a login gives runs `Within` it |
| syncs they made | stop pushing what they no longer reveal | each push runs as them, as they are then (`person_caller`) |
| references bound to them (#407's `bind_ref`, `resolve_as`) | stop resolving | the maker no longer reaches; health reports `maker_gone` on each, so an admin rebinds |
| dynamic leases they hold, one-time shares they made | revoked and ended | `Secrets::member_changed(project, user)` on the event, outside the workspace write |
| folders they shared with other projects | stop being shared once they may no longer manage the project, on their standing role | the same hook; `dead_exports` asks `maker_stands` on every read |
| backups, gateways, ACME bindings, sinks, notify URLs, rotators, outside databases and directories they set up | stop | `maker_reaches(by, [admin on the project])` on every use |
| keys they bound to hosts, placeholders made for their consumers | stop swapping (a read still gets a placeholder, never the value) | each swap asks again: the binding's `set_by` may still `admin` its folder, a placeholder's maker may still `reveal` there |
| their pending invites | revoked, or those their new role no longer gives | in the same write |
| open invites to them | revoked, whatever role they give; one made afterwards works | in the same write, by their account's address; one it can't find that way is refused when it's accepted, being older than their leaving |
| their personal overrides | stay (only they read them) | not v1 |
| approvals they gave on open change requests | no longer count | gates are checked as they are when applied |
| change requests they opened, approved or not | refused when applied (409 `stale`), and marked stale | `apply_request` asks again whether the author may still make each change, as they are then |

**Adopt.** An admin can adopt an identity, sync or bound reference that a former member made:
`POST …/identities/{id}/adopt` and its siblings. The admin becomes its maker, within their own
grant, and the audit log records the adoption. Nothing restarts on its own.

### The last owner

- The last owner who can sign in can't leave, be removed or be demoted: 409 `last_owner`.
- If every owner is disabled or deleted, the project keeps working for its other members. The
  operator or an admin then makes an owner, and the dashboard flags the project as "no owner"
  until then.
- Deleting an account removes its memberships through the same path as a removal. A project left
  without an owner is flagged the same way.
- Disabling an account (an admin, SCIM) keeps its memberships, but ends what a removal ends in
  roll secrets (leases, one-time shares, shared folders) and stops sandboxes holding values they
  copied: docs/accounts.md, "Offboarding".

### Audit

Every membership change is in roll's audit log (`GET /v1/access/audit?product=workspace`, the SIEM
sinks), as the account events are. Each row has:

- `action`: one of `member.invite`, `member.invite_revoke`, `member.accept`, `member.role`,
  `member.remove`, `member.leave`, `home.set`, `adopt`;
- the actor and the person it's about (both as `usr_…` with handles);
- the project;
- for a role change, the old and new role and environments;
- the client's address.

Tokens revoked because of a removal carry the removal's id in `why`. roll secrets' own
tamper-evident log records the removal hook's effects (leases revoked, shares ended), not the
membership change, which isn't a secrets event.

## Migration

Today every project has an `owner` column: a person's id, or empty for the operator's.

- `projects.owner` stays, renamed in the docs to the project's **namespace**: names are unique per
  namespace, and resources' places are keyed by it. A shared project's canvas is one canvas, keyed
  by its namespace, whoever moves things on it.
- A one-time migration (`workspace-members`) inserts `(project, owner, "owner")` into `members`
  for every project with a non-empty owner, in one write. Every person keeps exactly what they had.
- The operator's projects get no members. The operator or an admin can add people to them, which
  is the main way a company shares (D8).
- Homes start empty. Trust for existing resources keeps coming from `Owners` as before, so nothing
  that worked stops working, and nothing gains trust it didn't have.
- When two projects with the same name are both visible to one person, the dashboard shows them as
  `<namespace handle>/<name>`.

## Tables

In the workspace database (SQLite `workspace.db`, or the system database's `workspace` schema):

```sql
members(project_id TEXT NOT NULL, user_id TEXT NOT NULL,
        role TEXT NOT NULL,                 -- viewer | developer | admin | owner
        environments TEXT,                  -- JSON array, or NULL for the default
        added_by TEXT NOT NULL, added_at INTEGER NOT NULL,
        PRIMARY KEY (project_id, user_id)) WITHOUT ROWID;
CREATE INDEX members_user ON members (user_id);
project_invites(id TEXT PRIMARY KEY,        -- pin_…
        project_id TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE,
        email TEXT NOT NULL, role TEXT NOT NULL, environments TEXT,
        state TEXT NOT NULL,                -- pending | waiting_admin | used | revoked
        created_by TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
        used_by TEXT, used_at INTEGER);
homes(kind TEXT NOT NULL, ref TEXT NOT NULL, project_id TEXT NOT NULL,
      set_by TEXT NOT NULL, set_at INTEGER NOT NULL, PRIMARY KEY (kind, ref)) WITHOUT ROWID;
```

Deleting a project ends its invites and keeps its members and homes apart (`deleted_members`,
`deleted_homes`) in the same write, with the project itself (docs/workspace.md): nobody's grant
names it while it's deleted, and restoring it (roll secrets' recovery window, docs/secrets.md)
brings them back as they were.

## API and UI

### Routes

All are under `/v1/workspace`, and each has a catalogue row (`crates/roll-access/src/catalog.rs`):

| route | catalogue row | answer |
| --- | --- | --- |
| `GET /projects/{id}/members` | workspace `read`, `{id}` project | `Member[]` (email only for admin) |
| `PATCH /projects/{id}/members/{user}` | workspace `admin`, `{id}` | `Member`; 403 when either role isn't covered by the caller; 409 `last_owner` |
| `DELETE /projects/{id}/members/{user}` | workspace `admin`, `{id}` | 204; 409 `last_owner` |
| `DELETE /projects/{id}/members/me` | workspace `read`, `{id}`, session only | 204: leave; 409 `last_owner` |
| `GET /projects/{id}/invites` | workspace `admin`, `{id}` | `Invite[]` (never a token) |
| `POST /projects/{id}/invites` | workspace `admin`, `{id}` | 201 `Invite & {url}`; the link is shown once |
| `DELETE /projects/{id}/invites/{invite}` | workspace `admin`, `{id}` | 204 |
| `PUT /projects/{id}/homes/{kind}/{ref}` | workspace `admin`, `{id}`, plus `admin` outright on the resource | `{kind, ref, project}` |
| `GET /roles` | any grant (`AnyGrant`) | the built-in roles and their rules, for the builder and the members page |
| `GET /invites` | a person's session only | the signed-in person's pending invites, each with `inviter`: the handle of who sent it, or null |
| `POST /invites/{invite}/accept` | a person's session only | 200 `Member`; `{invite}` is its id or its link's token |
| `POST /invites/{invite}/decline` | a person's session only | 204 |

- The last three are a person's alone, like `/v1/accounts`. They go in permissions.md's
  "Classification" table, as roll's other person-only routes do.
- `crates/rolld/tests/auth.rs` proves the rest are classified. The `members/me` route needs its own
  row, so that a viewer can leave. It's `session_only` too: a token narrowed to reading never takes
  its person out of a project.
- `docs/workspace.md`'s contract and `apps/dashboard/src/lib/workspace-api.ts` change together, as
  the repo's rule says.

### Dashboard

- **Members** is a tab on `/dashboard/projects/$id`, with a table of handle, role, environments,
  added by and when:
  - Invite opens a sheet with an email, a role, and environments (for a developer).
  - A row's menu offers change role, remove, and, for yourself, leave.
  - Pending invites are listed under the table, with revoke.
  - Controls a member can't use are hidden, read from `GET /roles` and the caller's role, never
    guessed. The server decides anyway.
- **Invites** (`/dashboard/invites`) is where a signed-in person accepts or declines. Home shows a
  badge while one waits.
- The project sidebar shows each shared project with its namespace handle. On the canvas, a
  resource without trust shows "not trusted here".
- The secrets Access tab lists members beside tokens. "Who can read it…" (reach) names them.

### CLI

```
roll projects members list [--project P]
roll projects members invite EMAIL --role developer [--env development,staging]
roll projects members set-role USER --role admin [--env …]
roll projects members remove USER
roll projects leave [--project P]
roll projects invites list|revoke ID
roll projects roles
roll invites list|accept TOKEN|decline TOKEN
```

`roll redis create`, `roll sqlite create` and `roll mysql create` take `--project <name or id>`: the database is made in that project, by its
developers, admins and owners. Without it, it's made in the project of the app this directory is
linked to; with neither, only roll's admin makes one. On a roll that runs Postgres, `roll db create`
works the same for a project's admins and owners. `roll up` makes an app's databases in the app's
project.

The CLI signs in with `roll login` (a person's token). Accepting an invite takes a session, so
`roll invites accept` opens the browser.

### MCP

These are tools in `crates/roll-mcp`, one route each, listed in docs/mcp.md when they're built:

- `workspace_list_members`
- `workspace_invite_member`
- `workspace_set_member_role` (hinted destructive when it lowers a role)
- `workspace_remove_member` (destructive)

Accepting an invite isn't a tool, because it's a person's.

## Phasing

**v1: teams can share secrets.**

- members, invites, roles, removal, the last owner, migration;
- the session grant through the evaluator for **workspace and secrets**;
- `unprotected` rules and the developer's `environments`;
- homes for resources created through a project, and `trusts` over owners;
- removal's effects on tokens, identities, syncs, bound references, leases and shares, plus adopt;
- audit rows;
- the dashboard's Members tab and Invites page, the CLI, the MCP tools.

**v1.1: the products that already know their project.** Apps, previews and search become member
products. Previews is built (#524), and so is search (#808). The MCP gateway's upstreams joined
too: one registered in a project is its members' (docs/mcp.md, "In a project"). Then Postgres,
Redis and roll apps, so a teammate (and their bots, which act at the least of the bot's access and
theirs) adds a database or deploys a service without roll's operator.

**v1.1: groups, SCIM groups and time-boxed elevation** (design: [members-v1-1.md](members-v1-1.md)).
Groups hold roles on projects, and roles add up. A company's provider keeps a group's members over
SCIM. A member asks for a role on one project or environment for a few hours, and someone else
approves it through roll-access's approvals.

**Later:**

- the other products, one at a time, as each places its creates and resolves its project;
- custom roles;
- time-boxed memberships (`expires_at` on a member, Infisical's temporary access);
- elevation to one folder or key, and approval chains in sequence;
- project admins approving `ask` requests of their project's tokens;
- storage roles mapped onto IAM.

### Tests

There is one test per flow, in the files the repo already uses:

| test | file | what it proves |
| --- | --- | --- |
| members' lifecycle | `crates/roll-workspace/tests/api.rs` | invite, accept by the right address only, change role, remove, leave, `last_owner`, the migration making every creator an owner |
| roles as rules | `crates/roll-access/tests/access.rs` | each role's grant allows and denies what the role table says; an admin can't make an owner; `unprotected` matches only unprotected environments, never `production` |
| a canvas proves nothing | `crates/roll-access/tests/access.rs` | an admin of P who drops a foreign resource on P's canvas gains nothing on it; a home makes it count |
| every route classified | `crates/rolld/tests/auth.rs` | the new routes have rows; a non-member's project is a 404 for a session and for that person's token |
| secrets by role | `crates/roll-secrets/tests/api.rs` (also on Postgres) | on a project as it's made: a viewer can't reveal; a developer reveals in development, never reveals or writes production (protected from the start, no approvals), and once it asks for approvals their write there opens a request; an admin reviews; a removed approver's approval stops counting |
| an unprotected production | `crates/roll-secrets/tests/api.rs` | a project whose production isn't protected keeps it out of developers' default, is a Health finding naming what reaches it, and protecting it with no approvals clears it with writes still direct |
| checks and sandboxes | `crates/rolld/src/secrets.rs` (`a_sandbox_gets_…`) | neither a check nor a sandbox gets a new project's production |
| removal cuts off what they made | `crates/roll-secrets/tests/api.rs` | after removal, the person's confined token is revoked, their identity's login is refused, their sync pauses, and their bound reference stops resolving; adopt brings them back under the adopter |
| two nodes | `crates/roll-secrets/tests/nodes.rs` | a removal on one node stops the person on the other at once |
| the members page | `apps/dashboard/src/lib/workspace-*.test.ts` | which controls each role is offered |
| the CLI | `crates/roll-cli/tests/` | `roll projects members …` against a live API |

### What v1 leaves out

Built: memberships, invites (mailed when the address has an account), roles, change of role,
removal and leaving, the last owner, the migration, the session grant through the evaluator for
workspace and secrets, `unprotected` rules and a developer's `environments`, homes for creates and
`trusts` over owners and homes, D7's revocation and the audit rows (through the `member_events`
outbox), approvals by role and counted as applied, what a member made running at their rights now
(`maker_reaches` takes the action and scope each made thing uses: a backup schedule needs `admin`
and `reveal` on the whole project, a gateway or an ACME binding `admin`, an identity's login every
action of its rule; so a removal or a demotion stops or narrows them at once), the Members tab and
the Invites page, the CLI, the four MCP tools.

Homes are kept only for kinds whose ids a product never gives out again (Postgres, Redis, streams,
NoSQL, search clusters, apps services: `roll_workspace::members::HOME_KINDS`). A bucket, a queues
vhost, a tasks tenant or a repo goes by a name someone else can make again after it's deleted,
and those products don't tell the workspace when they delete one, so a home kept by name would
hand the new one the old one's trust: they get no home (their trust comes from `Owners` alone).
A product that deletes a resource drops its home and canvas places (`Workspace::forget_resource`;
roll apps does on purge). A person's own grant never proves a resource is theirs: placing or
homing one takes `Owners`, or a home already in the project.

Not yet:
- **roll previews** stays owner-only (its routes reach shells, files and branches' credentials):
  only a project's owners (and admin accounts) reach its previews, and team-access previews open
  for its owners and admins, until previews decide by role (v1.1);
- deleting a removed member's personal overrides, and **adopt**;
- reach listing members beside tokens, and health's `maker_gone` findings;
- one link that makes an account and accepts (D5's waiting invite: an address without an account
  waits until roll's operator or an admin makes it, then the same link works);
- the namespace handle beside a shared project's name in the sidebar, the "not trusted here" mark
  on the canvas;
- the two-node test (`crates/roll-secrets/tests/nodes.rs`): every check reads the shared databases
  on each request, so nothing is held per node.

## Open decisions

These are the user's to make. The design above uses the first option of each.

- **D1. Role names.** (a) `viewer`, `developer`, `admin`, `owner`; (b) Infisical's `viewer`,
  `member`, `admin` plus `owner`; (c) Doppler's `viewer`, `collaborator`, `admin` plus `owner`.
- **D2. Does a viewer reveal values?** (a) No: viewer is roll's `read`, names and history only;
  (b) yes, in unprotected environments (Doppler's viewer reads secrets).
- **D3. A developer's default environments.** (a) Every environment that isn't protected, with
  production only by naming it (needs the `unprotected` rule field, which never matches an
  environment named `production`, protected or not; a new project's production also starts
  protected, with no approvals); (b) every environment; (c) none until named.
- **D4. Does a project admin see production values by default?** (a) Yes, an admin is everything
  in the project (Infisical's and Doppler's admins); (b) no, managing isn't seeing (1Password):
  admins get `admin` everywhere but `reveal` only in the environments their assignment names.
- **D5. Inviting someone without a roll account.** (a) The project admin's invite waits for the
  operator or an admin; (b) project admins invite freely; (c) only people who already have an
  account.
- **D6. Homes.** (a) A resource made through a project belongs to it, and that replaces accounts'
  per-user "Phase 2" owners; (b) keep per-user owners per product, and trust only through owners.
- **D7. Removing a member and their tokens.** (a) Revoke their tokens confined to the project at
  once, audited; (b) only narrow them (they stop reaching the project but stay listed as live).
- **D8. Members on the operator's projects.** (a) Yes, the operator or an admin adds people to
  them; (b) no, people share only projects a person made.
- **D9. roll's admin accounts.** (a) An admin stays the operator in every project; (b) an admin is
  a member like anyone else in projects, and the operator only on server-wide routes.
