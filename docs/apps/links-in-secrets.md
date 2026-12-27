# Links in roll secrets

This is the design for the last part of "roll secrets as the env store" (docs/apps/README.md). It
covers how a service's links (`DATABASE_URL`, `REDIS_URL`, a bucket's keys…) become
per-environment keys in the service's folder, `/services/<service id>`. #1805 moved plain
variables there. Links are harder for two reasons. They carry credentials that roll issues and
revokes. And a preview's environment inherits from a base whose links name production's
resources.

## Where links are today

- A link is a row in roll apps: kind, ref, prefix and options. Postgres, Redis and NoSQL links are
  read again at every deploy. A link to a bucket, a stream, a search cluster, a queue or a tasks
  tenant has a credential of its own, minted once through roll secrets' providers
  (`RollResources::link`). apps keeps that credential sealed (`links_minted`), revokes it on
  unlink, and rotates it with `link_revocations`: the old credential is revoked only when no
  deployment can still hold it.
- A preview (`pv-…`, ephemeral) gets none of a resource's variables from apps. roll previews
  writes its branches' URLs as the preview environment's own keys at `/`. roll secrets leaves out
  the base's links to a branched parent (`followed`), and previews sets each of them from the
  branch.
- A `data: "branch"` environment gets its branches' credentials from `env_branches`. Any roll
  secrets key linked to a resource the service links itself is dropped there.

## Decisions

1. **A link becomes roll secrets' own linked keys, one set per environment.** roll apps writes
   the link's keys into `/services/<id>` of each standard environment the service has, with
   `link: {kind, ref, field, mode, options}` and the existing providers. These are:
   - Postgres `url` (the owner role, `live`), Redis and NoSQL `live`;
   - bucket, stream, search and queue `managed` (issued per key, so per environment); tasks
     stays roll apps' own, as roll secrets has no provider for it ("Managed kinds", below).
   Parts such as `PGHOST` aren't keys: roll apps derives them from the folder's URL at each
   deploy, and a roll secrets key of the same name wins over a part. A link with a prefix writes
   prefixed names; changing the prefix deletes the old names in the same change. apps keeps its link row as the declaration: the canvas draws it, previews
   branches from it, and `data: "branch"` branches from it. apps stops minting and sealing
   credentials for a link that has moved.
   - **Not written there:** an ephemeral environment (previews fills a preview's), and a
     `data: "branch"` environment's branchable kinds (they keep coming from `env_branches`, as
     today). `service` links stay apps' own. Their values are apps' internal addresses, not
     credentials.

2. **Link keys are never inherited from a base.** Today roll secrets can't express this.
   `followed` covers only parents that the preview branched. A link to a parent that wasn't
   branched resolves from the base: production's bucket key for a trusted preview, staging's for
   an untrusted one. apps gives a preview neither today. Two things are needed:
   - **roll secrets:** a reserved tag, `no-inherit`, on a key. An environment based on the key's
     environment doesn't inherit the key. Nothing is read, issued or decrypted for it, and it is
     left out of the base's entries in `view_in`, so values, resolves, reveals, digests, listings
     and syncs all agree. Like `sensitive`, the tag can't be taken off: only deleting the key
     removes it, so no admin can hand a preview production's link by editing tags. apps sets it
     on every link key it writes.
   - **Nothing new for previews.** A preview's folder simply has no link keys. Its root has
     previews' branch values, so the folder no longer shadows them (rolld's `over_root`). A
     followed key in the folder would drop the root's value of the same name, which is why
     `followed` alone isn't enough.

   The alternative is a path rule: "a linked key under `/services/` is never inherited". It needs
   no tag, but it hard-codes apps' path into roll secrets. We recommend the tag.

3. **roll secrets issues, rotates and revokes. apps decides when.**
   - **Unlinking** deletes the keys in every environment's folder as the caller, with
     `retire_now` (#2011): roll secrets ends what it issued for them at once, a previous version
     still in its grace too, unless a key that stays holds it. The grace is for rotations only.
   - **Deleting a service** deletes its link keys at once, as the person, the same way. Deleted
     for good, its whole folder goes (#1850: roll secrets' folder delete as whoever deleted it,
     with `retire_now` from rolld's purge). A prefix change's old names go the same way (the new
     names hold the same credential, so it stays).
   - **Postgres's rotation** is `live`: roll secrets' rotate already calls apps' rotation, which
     redeploys first, so nothing changes there.
   - **A managed key's rotation:** apps' "revoke only when nothing that may hold it runs" is
     stronger than roll secrets' `grace_minutes`. apps' rotate calls roll secrets' key rotate with
     the longest grace (7 days). Once nothing that may hold the old version runs, apps'
     `revoke_pass` calls `Secrets::retire_previous_now`, which moves that version's retirement to
     now. No hold is open-ended: the grace still ends it, and a leak's rotation ignores the grace.

4. **The move happens as the caller, like #1805's variables.** `POST …/variables/move` and a
   deploy's on-the-way move also write the environment's link keys. The write is one change with
   the variables, made by the caller's grant: a change request where approval is needed, and the
   link stays apps' when the move is refused. roll secrets checks the link itself, as it checks
   any link (the caller may reveal the resource). A moved minted link gets a new credential per
   environment from roll secrets. apps' old shared credential goes into `link_revocations` once
   every environment that uses it has moved, and the existing pass revokes it when no deployment
   holds it.

5. **Deploys.** A link whose keys apps wrote are all in the environment's folder isn't resolved
   by apps; any other link is, and the folder's keys still win over it by name. A
   `data: "branch"` environment keeps dropping roll secrets keys linked to its own resources
   (`parents`), and gets its branches through apps. A link key whose resource is deleted or not
   answering is left out of roll secrets' resolve: apps reads the link itself, and a deploy stops
   when it can't either, naming the variables and the link (README, "Secrets and environments").

6. **What apps wrote is recorded** per service, environment and link (`link_keys`): the names, a
   change request it waits on (no deploy opens another), or the caller roll secrets refused (their
   deploys don't ask again; linking or `POST …/variables/move` does). Unlinking, a prefix change
   and the service's delete remove only those names, and only as the folder's own `no-inherit`
   links to that resource: never a key a person put there, nor one inherited or imported. An
   unlink waits (409) while a change request for the link's keys is open, or when deleting them
   needs approval. A refused link never holds the variables' move: they move without it, and the
   answer says why (`links_refused`). Moving the service to another project or owner deletes
   those names from the old project's folders first, the same way, as the mover and with the
   immediate retire (#2016), so their issued credentials end at once; what roll secrets refuses
   stays, named in the move's `left_out`, and is tried again at its next move or delete (README,
   "Moving to another owner").
   Another service never reads a link's keys (`${{ api.DATABASE_URL }}`, a template's link):
   `own_values` skips them.

## What changes

- **roll-secrets:** the `no-inherit` tag (`names.rs`, the base step of `view_in`, sticky like
  `sensitive`) and `retire_previous_now` (point B). Nothing else changes: links, providers, `followed`
  and the move's change requests already exist.
- **rolld:** `ForApps::write_folder` takes link ops (`FolderVar` with `link`), and unlinking
  deletes link keys through it. `ForApps::service_keys` lists the root's and the folder's keys
  (no value).
- **apps-control:** link keys are written on link, on the move and for new environments. A moved
  link is skipped in `resolve_vars`, and the minted credential is retired through
  `link_revocations`. The listing shows a moved link's keys with `path` and `source: "link"`.
- **Tests:** one flow in `rolld/tests/secrets.rs`. A linked Postgres's URL is in production's
  folder, and a preview based on production gets its branch's URL, never production's.

## Decided with roll secrets' owner (2026-12-04)

- **A.** A `no-inherit` tag, not a path rule (roll secrets doesn't know apps' folder layout). It's
  sticky, filtered in `view_in`'s base step only, and roll secrets builds it in its own PR
  (`secrets-no-inherit`).
- **B.** No open-ended hold. The grace (7 days at most) applies, plus
  `Secrets::retire_previous_now(project, env, key, version, by)`, called by apps as the maker.
  It's in the same roll secrets PR.
- **C.** Agreed: apps writes link keys as the caller, and unlinking makes roll secrets revoke.

Build order: #1899 was Postgres and Redis (live, nothing minted) on top of A, with the flow
test. The managed kinds and B's use came next (below).

## Managed kinds (decided while building them)

- **Which kinds.** Bucket, stream, search and queue: roll secrets' providers for them issue a
  credential (`managed`). **Tasks stays roll apps'**: roll secrets has no tasks provider, and its
  signing keys are read with the link's own key at each deploy, which no provider field covers.
  NoSQL is live in roll secrets, like Redis; it isn't moved yet (no one asked for it here).
- **Which keys.** The provider's suggested fields for the resource, under the names roll apps'
  link already sets (`LinkField`, `Resources::link_fields`): the credential's fields `managed`,
  the rest (an endpoint, a region, a bootstrap address) `live`. A managed key carries the link's
  options (a search key's indices and access) and `grace_minutes: 10080`, roll secrets' longest.
  One credential's keys are written together, so they share one issue: one of them missing
  writes them all again, and one of them that someone else holds keeps the link roll apps' in
  that environment (its keys would name two credentials).
- **The shared credential is handed over, not rotated.** Once every environment that uses the
  link (standard, without data of its own) has its keys in the folder (written, no request open),
  `Store::retire_link_minted` drops the link's own credential and records it in
  `link_revocations` in one write. Each environment's window ends at its own `link_keys` change
  (`windows`: its deploys made after that read their keys from the folder, so they don't hold it
  and aren't warned about), and a deploy that hands it over isn't counted. An environment with
  data of its own counts up to the last of them: switching to `data: "branch"` doesn't redeploy,
  so what it ran with may still run. It's revoked once nothing made in those windows runs, with
  no deadline: roll apps knows what holds it, so a held or frozen environment never loses it. An
  environment made since, or one whose move was refused,
  gets the link's own credential minted again at its deploy (`links.handed_over` says which links
  make none until then); it's handed over again once that environment's keys are in.
- **Rotation.** `POST …/links/{kind}/{ref}/rotate` checks every moved environment before it
  rotates any: the keys are there (409), and the caller may write them (403). roll secrets shares
  an issued credential only within one folder (#1976; only a resource with one credential per
  project, `LinkProvider::exclusive_for`, shares across the environment, and none of the kinds
  roll apps moves is one), so a service's rotation never reaches another service's keys: #1958's
  409 for a credential shared with another service's folder is gone. Then the link's own
  credential, where an environment still runs with it, then roll secrets rotates each moved
  environment's keys as the caller (one key: those sharing its credential rotate with it), then
  it redeploys. One roll secrets fails past the checks leaves the rest rotated, redeployed and
  audited, and the answer (409) names it. Each rotated environment gets a
  `link_revocations` row whose kept value is a `Retire` (environment, key, previous version, who
  rotated it as roll secrets names a maker) instead of a credential's handles. `revoke_pass`
  checks only that environment's deployments for it, then calls `retire_previous_now` as that
  maker. Whatever roll secrets answers, the row goes: a refusal means the grace ends it.
  A rotation roll secrets makes on its own (scheduled, a person's in roll secrets) keeps its
  grace: roll apps doesn't know it happened.
- **What a deploy may leave out** (roll secrets' limits, 2026-12-05). rolld's `ForApps` leaves
  out only roll apps' own `live` link keys in the folder whose read failed (the resource gone, not
  answering, or out of its maker's reach): their value comes back empty, and they're taken out of
  the values as well as the problems, so roll apps reads the link itself and says so. A `managed`
  key's problem is its stored value's (a decrypt or integrity failure), and any other problem
  (a type rule's misfit, a reference's) stays: the deploy fails as for any key. A refusal of the
  whole resolve is an error before that. The log line names the key and the class
  (`link_unresolved`), never the problem's words, which can name a host. A managed link with some
  keys left out has all its keys left out, which stops a deploy. The rule stays in rolld until a second
  product needs it (then roll secrets makes it an option, `partial_links`). A managed key whose
  resource is deleted still resolves its stored value: roll secrets ends what it issued, at once,
  when the key is deleted (unlink, the service's delete).
- **Saying it.** An environment's view lists `credentials_ending`: each deployment (or an instance
  or template, no deployment named) still holding a rotated credential whose grace ends within a
  day, with the time. The dashboard shows it among the environment's conditions, with Redeploy.
- **Options.** Changing a search link's `indices` or `access` once its keys are in a folder (or its
  credential was handed over) is a 409: the keys keep the options they were issued with, and
  nothing reissues them. Unlink it and link it again.
- **Moving away.** A service moved to another project or owner takes its link keys, live and
  managed, out of the old project's folders with `retire_now` (#2016): its issued bucket, stream,
  queue and search credentials end at once. A move to another project of the same owner deletes
  them before its write, as the mover. A transfer to another owner deletes them right after its
  write, as whoever offered it, at their rights then (roll secrets' `delete_keys_as_maker`), and
  as the accepter only if that's refused. A refusal never holds the move; the keys stay, named in
  `left_out`, recorded (`left_link_keys`, with who made or offered the move) and tried again as
  them by the prune sweep every hour and at the service's next move or delete, past its purge,
  until they're gone. The old `/services/<id>` folder stays: it holds the variables the service moved there,
  which stay the old project's, and roll apps never deletes a folder it doesn't purge.
- **Not done.** Two services that linked one resource with the same
  options before #1976 still share one credential in an environment until either folder's next
  rotation, which splits it (the rotated folder gets its own, and the other keeps the old one).
