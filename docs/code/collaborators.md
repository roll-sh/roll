# Repo collaborators

Status: the access layer and its routes are built (`crates/code-control/src/collaborators.rs`);
the dashboard and invitation mail are next. GitHub's "outside collaborators": a person given read, write or admin
on one repo without being in its owner's org, or on a person's own repo (a personal repo today has
exactly one person who can write it, its owner). Ranked first among the gaps a GitHub user misses
(docs/dashboard-polish.md, "Next").

## What a person sees

- A repo's settings have a **Collaborators** section (its admins): a person picker (anyone with a
  roll account), a level (read, write, admin), and the people with their levels, each removable.
- Adding someone sends them an **invitation**, listed at `GET /v1/code/me/invitations` (the
  dashboard's strip; an inbox row and mail come with the dashboard). They accept or decline it
  themselves. Access starts when they accept (GitHub's way: nobody is put into a repo, or its
  notifications, without saying yes). An invitation expires after 7 days.
- An accepted collaborator sees the repo as its owner's members do at that level: it lists among
  their repos, its private pages answer them, git clone and push work with their own token, and
  their own token's grants don't change (an owner token carries no collaboration, as it carries
  no org reach: a signed-in session does).
- Removing them (or their leaving) ends it at once: their next request is a 404 for a private
  repo, as for anyone.

## Where it's decided

roll code decides its own callers (rolld's gate passes `/v1/code` and `/git` through:
`crates/rolld/src/auth.rs`, `Access::Product`), so this is code-control's alone.

- **Storage** (`code-sql`, one new module `collaborators.rs`):
  `repo_collaborators (repo_id, owner_id /* a user owner */, permission /* read|write|admin */,
  state /* invited|accepted */, invited_by, created_at, accepted_at, PRIMARY KEY (repo_id,
  owner_id))`, an index on `(owner_id, state)`. A repo's delete, transfer and an owner's delete
  remove its rows (a transfer keeps them: the people stay the repo's).
- **The caller** carries them, read on the request like its orgs (never cached; AGENTS.md:
  access is looked up on every request): `Caller::Owner` gets `repos: RepoGrants`
  (`Arc<BTreeMap<repo_id, RepoPermission>>`, accepted rows only), filled where a person's caller is
  built: `session_caller`, a person's own token (`lib.rs:1104`), `person_caller` (bots' askers and
  principals, `bots/mod.rs:701`). Agent tokens, automations and an org's own token get none (they
  aren't a person). About ten constructions; every match on `Caller::Owner { .. }` is unaffected.
- **The one check**: `Code::permission_on(caller, r)` (`bots/mod.rs:706`) becomes the higher of
  the owner-level permission and the caller's grant on `r.id`. `can_read`, `check_write` and
  `check_manage` already go through it, and so do the repo lists (`list_repos` filters with
  `can_read`), search, the inbox's readable filter and `person_caller`-based re-checks (a person's
  later acts at their rights now). A grant never reaches the owner: `owns`, `manages`, tokens,
  billing, bots of the owner, packages (`rolld/src/packages.rs` stays owner-level) and the GitHub
  bindings keep asking `repo_permission(caller, owner_id)`.
- **Bots** act at the least of their own access, their asker's rights and their person's
  (`BotCaller`, docs/code/bots.md §4.1), worked out over owners' repos (`bots/access.rs`): a
  collaboration doesn't reach a bot, a personal one included (first version; a person's bot
  working a repo they collaborate on is a later decision). `repo_grant` answers none for a bot's
  token.
- **Admin as a collaborator** manages the repo's settings (`check_manage` goes through
  `permission_on`), never the owner's: that's GitHub's repo admin.

## Routes

Under `/v1/code/repos/{owner}/{repo}/collaborators` (routed by repo on a fleet,
`cluster::classify`):

- `GET` (readers who can write: the list with levels and states), `PUT /{name} {permission}`
  (admins: invite, or change a level), `DELETE /{name}` (admins, or the person themselves:
  leaving).
- `POST /collaborators/{name}/accept`, `…/decline`: the invited person only (`person_only`).
- `GET /v1/code/me/invitations`: a person's pending ones (the dashboard's strip and inbox).

Each needs its catalogue row or `prefix-reviewed.txt` line, a `no-tool.txt` line (a person's
call: granting access is never an agent's), its row in docs/code/test-coverage.md and the route
matrix (`routes.rs`), and its section in docs/code/http-api.md with `code-api.ts`.

## Security notes

- Granting is an admin's, never a bot's or an agent token's (`refuses_without_person`), and every
  grant and removal goes in the repo's audit log.
- A grant is to a person (a user owner), never an org or a bot.
- Reads re-check on every request; nothing caches a grant.
- `person_caller`'s re-checks (what a person made acts later only at their rights now: AGENTS.md)
  see removals at once.

## Tests

- `code-control/tests/collaborators.rs` (new): invite, accept, read and push a private repo,
  levels, decline, expire, remove; a bot's ceiling; the route matrix rows in `routes.rs`.
- Dashboard: the settings section and the invitation strip.

## Order

1. Storage, the caller's grants, `permission_on`, and the routes (one PR, the security review's).
2. The dashboard (settings, the strip, the inbox row).
3. Mail for invitations.
