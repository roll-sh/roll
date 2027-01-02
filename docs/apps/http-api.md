# roll apps HTTP API

The contract between `crates/apps-control` (`/v1/apps`) and its clients:
`apps/dashboard/src/lib/apps-api.ts`, `roll` (`crates/roll-cli/src/apps.rs`) and the MCP tools on
feature/roll-mcp. Change them together.

- Bodies are JSON unless a route says otherwise. Every error is `{"error": string, "code"?: string}`
  with the status below: `error` says it to a person, `code` (one of "Error codes") says why to a
  client that acts on it. A body field a route doesn't take is a 400 naming the ones it does
  (`unknown field nmae: this takes name, source, build or run`). A failure of roll's own database
  says only `internal error (ref <id>)`: the cause is in rolld's log, on the line with that
  `reference`, never in an answer, a deployment's `error`, an event, a service's log or a commit
  status. Times are unix
  milliseconds. Ids: `svc_…`, `dep_…`, `run_…` (12 lowercase base32
  characters after the prefix).
- The routes sit behind rolld's gate (the operator token, or roll MCP's scoped tokens). roll
  apps checks no token itself, except a deploy hook's own (`/v1/apps/hooks/…`) and a saved
  query link's (`/v1/apps/query-links/…`), each the secret in its URL. A project at its spend limit answers 409 `spend_limit` on what would run (deploys, jobs,
  consoles, sandboxes), and its visitors get a 402 page.
- `{env}` is an environment name: 1–32 characters of `[a-z0-9-]`, not starting or ending with
  `-`. `production` is the one environment that `deploy` (not `write`) guards.
- `mcp` is the environment of roll's MCP gateway (README, "The mcp environment"). Only `mcp-`
  services run there, and they run nowhere else. Only the gateway, in process, writes to an
  `mcp-` service or to the `mcp` environment, opens a shell, exec or tunnel into it, or reads
  its files or its variables' values. Anyone else, the operator included, gets a 403 naming
  `PATCH /v1/mcp/upstreams/{id}`. Making an `mcp-` service or renaming one to `mcp-` is refused
  too, with a 403 that says to register a server with `POST /v1/mcp/upstreams {stdio}` or choose
  another name.
- Live streams are server-sent events (`text/event-stream`): each event is `data: <json>`; the
  stream starts with what is already there (`?tail=N` lines) and follows until the client goes.

## Error codes

A refusal a client can do something about carries a `code` beside `error`. Branch on the code,
never on the words of `error`, which change. A refusal without one says all it has in its status
(a 400 is a request to fix, a 404 isn't there or isn't yours, a 503 is worth trying again in a
moment), so there are no `not_found` or `conflict` codes. Every code in the table is a 409 but
`region_unavailable`, a 400; new ones may come, so treat one you don't know as its status.

| Code | Status | Meaning | What to do |
|---|---|---|---|
| `frozen` | 409 | The environment's deploy freeze is on | Wait for it to end or lift it (`freeze: null`); an admin deploys anyway with `X-Roll-Override: 1`. A rollback to what was live is never frozen |
| `held` | 409 | The environment's deploys are held (by a person, or after a rollback) and this service's can't wait built beside the live one | Deploy it by hand, or end the hold (`held: false`) |
| `needs_approval` | 409 | The deployment waits for the environment's approvals | `POST …/deploys/{dep}/approve` by people who didn't start it, or an admin's `X-Roll-Override: 1` |
| `paused` | 409 | The environment is paused | Resume it (`PUT …/environments/{env}` with `paused: false`), then ask again |
| `spend_limit` | 409 | The project reached its spending limit for the month | Raise it (`PUT /v1/apps/projects/{project}/limits`) or wait for the month to turn |
| `not_deployed` | 409 | Nothing is deployed in the environment yet (nothing to open a console in, run a job on, promote or roll back from) | Deploy it first |
| `image_gone` | 409 | The deployment's image isn't kept: never built, or pruned | Deploy its revision again |
| `stale` | 409 | What the request acts on moved on since it was read: a transfer no longer pending, a deploy, job or run no longer running, a rollout not waiting, a closed alert, a link or domain changed meanwhile | Read it again and decide from what's there now |
| `name_taken` | 409 | The name is taken: a service's in the project (a deleted one holds its name for 48 hours), or a hostname | Pick another; for a deleted service's, restore it or delete it for good |
| `domain_held` | 409 | The custom domain is another service's | If it's yours, prove it and take it: `POST …/domains/{host}/claim` |
| `dns_conflict` | 409 | `…/configure` found records at the name that point elsewhere | Send it again with `replace: true` to swap them for roll's CNAME |
| `move_blocked` | 409 | Something ties the service to its project (links, routes, a private network, sandboxes, preview environments): `error` names them | Remove them, then move or offer it again |
| `secrets_switch` | 409 | The move would change which project's secrets its environments get | Move it with `secrets: "switch"` once that's meant |
| `already_offered` | 409 | The service is offered to another project already | Cancel that transfer first |
| `limit_reached` | 409 | A fixed cap is reached (log drains, notification targets, custom domains, open silences, shells, tunnels, sandboxes, jobs at once, a project's template previews): `error` says which | Remove or end one, then ask again |
| `idempotency_key_reused` | 409 | The `Idempotency-Key` was used for another deploy | Send a new key |
| `no_registry` | 409 | No image goes through roll's registry for this service: no roll packages on the node, a runtime that can't pull from it (Fargate), or a project that stands for no roll code owner (the operator's) | Upload the archive instead (`application/x-docker-image`); `roll deploy --local-image` does on its own |
| `region_unavailable` | 400 | `run.region` (a service's, an environment's, or `roll.toml` `[app.run]`'s at a build) names a region this deployment doesn't run services in | Pick one of `GET /v1/apps/regions`' `available`, or leave it out for the default |

One more is roll secrets' own, answered the same way: 403 `step_up_required` to a signed-in
person's session that hasn't signed in or confirmed it's them in the last two hours (README,
"Permissions and MCP"):

- on production: `…/variables/values`, `…/registry-login`, `…/shell`, `…/exec`, `…/tunnel`,
  `…/files` (`GET` and `PUT`), `POST …/shell/sessions`, a job's `…/logs`, a sandbox's
  `POST …/sandboxes`, `…/exec` and `…/files`, `…/deploys/{dep}/image`, `DELETE` of the
  environment, a `PUT` of it that lowers a gate (fewer `approvals`, a `freeze` lifted or changed,
  any `access`, `wait_for_ci` off, `egress` opened, a `mirror` set, moved or widened),
  `POST …/hook`, `…/config/rotate` and `…/template/rotate`, a `…/volume/backups/{bid}/restore` of
  production's backup (`from` production, or none into production), and what chooses the code
  production runs (README, "Permissions and MCP": these also need `reveal` on production, a 403
  whose `error` names what was asked without it, such as "changing production's variables needs
  reveal on production as well as deploy: …"): a `PATCH /v1/apps/services/{id}` that changes it,
  a production deploy of a `revision` other than its branch's head, or of code from outside the
  service's source (a gzipped tree, an `application/x-docker-image` archive, an `image` other
  than its own: `roll apps deploy .` and `roll up`), a `POST …/production/jobs` (`roll apps run`),
  a `POST …/production/promote` (from a `pv-`, ephemeral or untrusted environment it's a 400), a
  `PUT` of production that changes its `branch`, sets `deploy_tags` to a new pattern, adds or
  changes one of its `snippets` or `routes`, sets or changes its `pages`, or sets, moves or widens
  its `split`, a restore of another environment's backup over production's volume (`from`
  another; from a `pv-`, ephemeral or untrusted one it's a 400), and any `PATCH
  …/production/variables`. A token that deploys production from CI with any of these, Terraform's
  included, needs `reveal` on production as well as `deploy`; streams ask before the upgrade;
- anywhere: `POST …/template/queries/{q}/links`, a `PATCH …/template/queries/{q} {query}` or a
  version's `…/restore` of a query with live links, `POST …/links/{kind}/{ref}/rotate`,
  `DELETE /v1/apps/services/{id}` and `POST …/transfer`.

Confirm (`GET /v1/accounts/me/reauth` says how), then ask again; tokens and the operator never
get it.

And roll secrets' approved reveals (#2892), answered with its codes too: 403
`reveal_approval_required` where what a reveal shows (`…/variables/values`, a shell, an exec,
`…/files`, a job's output, a sandbox with `variables: true`) comes from an environment that asks
another person to approve each reveal and no approved request of the caller's covers it, or
`lasting_approval_required` (with `lasting`, the registration) for a lasting one. `error` is roll
secrets' words (how to ask, the CLI's command too), and `link` the dashboard's page to ask on
(`/dashboard/projects/{project}/secrets?env={env}&tab=requests`, with `&path={folder}&keys={a,b}`,
the ask filled in, when roll secrets said which folder and keys it refused). Ask, then once it's
approved, ask again: an approval is good for one reveal, within an hour.

## Routes and actions

`docs/apps/openapi.json` is this table as OpenAPI 3.1: one operation per row, with its path
parameters, the words below, and the permission it needs as `x-roll-action`. The shapes stay
here. `api.rs::the_openapi_spec_is_the_contract_and_the_router` fails when the router serves a
route this table doesn't list (or the reverse), and when the spec is stale:
`ROLL_OPENAPI=write cargo test -p apps-control --test api openapi` writes it again.

`action` is what the permissions catalogue (feature/roll-mcp, product `apps`) classifies the
route as. "deploy*" means `deploy` when `{env}` is `production`, else `write`.

| Route | Body | Answer | action |
| --- | --- | --- | --- |
| `GET /v1/apps` | | `Overview` | read |
| `POST /v1/apps/quote` | `{ run?: Run }` (as `NewService`'s, checked as it is) | `Quote`: what a service run so costs at most, before it's made | read |
| `GET /v1/apps/health` | | `{ key, resealed, unopened, finished_at, views, template_previews }`: `template_previews: { open, cap }` the preview databases (README, "Templates in previews") open across every project and this node's cap on them (`ROLL_APPS_TEMPLATE_PREVIEWS_NODE`, default 50), counting what holds a volume (a deleted template service's previews too); a new one past it is made left out: no passwords, a deploy into it `inactive` saying why, and a preview that links it comes up without it; `views: true` says this roll apps has [views](#views) (roll previews checks it before it asks; a node that predates it leaves it out); the reseal under the current deployment key (docs/secrets.md, "Key rotation"): `key` the current key's id (a hash, never the key), `resealed` `"all"` once a pass under it finished with every value opened (or no other key opens anything), a pass that started after every node on the old key stopped being live (each node's heartbeat a minute, live 5 minutes after; docs/secrets.md, "Key rotation"), else how many were sealed again so far; `unopened` values no key the node has opens; `finished_at` the pass's end (null while one runs) | operator only (whether the previous key can go is the operator's question) |
| `GET /v1/apps/ssh` | | `{ listening, host, port, host_key, fingerprint, known_hosts }`: the SSH listener (`ROLL_APPS_SSH_LISTEN`; README "Plain SSH, scp and rsync"): where people reach it (`host`, `port`, `known_hosts`: null when it's off), its Ed25519 host key as an `authorized_keys`-style line and its `SHA256:` fingerprint, the same on every node | read (any grant: nothing in it is a secret) |
| `GET /v1/apps/regions` | | `Region[]`, `{ id, name, default, available, disks }`: where services may run (`disks`: whether one may have a volume there; not on the fleet yet, and `run.volume` is a 400) (README "Region"). Today one row, this deployment's: `ROLL_APPS_REGION`, else the edge's region, else `local` named "This server" | read (any grant: the deployment's, the same for everyone) |
| `GET /v1/apps/egress-ips` | | `EgressIps`, `{ ips: { address, region, family: "ipv4" \| "ipv6" }[], stable, source: "node", note: string \| null }`: the addresses services' outbound connections leave from, as the operator names them (`ROLL_APPS_EGRESS_IPS`; README "Outbound IPs"); unset, `ips: []`, `stable: false` and the note. Never guessed by asking an outside service | read (any grant: the deployment's, the same for everyone; `private, no-cache`) |
| `POST /v1/apps/plan` | `PlanRequest` | `Plan`; with `roots: true` (a repo or a Git URL, no `root`): `{ roots: { root, provider, framework? }[] }`, the folders up to three levels down that build on their own (a start command, a framework or a Dockerfile: no library package, docs or dependencies), at most 20 | read |
| `POST /v1/apps/projects/{project}/export` | `{ databases? }` (`{"postgres:<ref>": "db"}`: the names of the databases its services link, as the caller lists them; one not named is named after its ref) | `{ roll_toml, notes }`: its services (source, branch, the run settings that differ from a new service's), the postgres and redis databases they link, variables by name only in its header; read back with the parser `roll up --all` uses before it's answered; 409 for a project with no service | read |
| `GET /v1/apps/projects/{project}/status-page` | | `{ title, url, items }`: the project's public status page; 404 without one | read |
| `PUT /v1/apps/projects/{project}/status-page` | `{ title?: string /* 1–80, default "Status" */, items?: { service, environment?, check? \| heartbeat? }[] /* at most 50; none: every check and heartbeat of its environments */ }` | `{ title, url, items }`: made (a new public name, `status-<slug>.<domain>`) or changed (its name kept) | admin (it makes the project's service names public: a person's call, not a token's write) |
| `DELETE /v1/apps/projects/{project}/status-page` | | 204: taken down | write |
| `GET /v1/apps/projects/{project}/status-page/incidents` | | `{ incidents: { id, title, state, started_at, resolved_at, automatic, updates: { at, state, text }[], scheduled: { from, until } \| null /* a maintenance's window, ms */ }[] }`: the last 90 days' and the open ones, newest first (at most 200) | read |
| `POST /v1/apps/projects/{project}/status-page/incidents` | `{ title: string /* 1–120 */, state?: "investigating" \| "identified" \| "monitoring" \| "resolved" \| "scheduled", text: string /* 1–2000 */, starts_at?: number, ends_at?: number /* a scheduled maintenance's window (unix ms, only with state scheduled): starts in the next 90 days, lasts at most a week; roll moves it to maintenance at its start and resolves it at its end */ }` | 201 `{ id }`: a person's incident on the page; 404 without a page | write |
| `POST /v1/apps/projects/{project}/status-page/incidents/{iid}/updates` | `{ state, text }` (`state` as a new one's, or `maintenance`; never `scheduled`) | 204: an update (at most 100 an incident); `resolved` closes it | write |
| `GET /v1/apps/projects/{project}/board` | | `{ panels: { title?, service, environment, metric }[] }`: the project's board, in order (none when nobody made one) | read |
| `PUT /v1/apps/projects/{project}/board` | `{ panels: { title?: string /* 1–60 */, service: string /* the project's */, environment?: string /* default production */, metric: "requests" \| "errors" \| "error_pct" \| "p50_ms" \| "p95_ms" \| "p99_ms" \| "cpu" \| "memory_bytes" \| "instances" \| "cold_starts" \| "egress_bytes" \| "over_capacity" \| \`app:${string}\` /* one of the app's series */ }[] /* at most 24; none removes it */ }` | the board as kept | write |
| `GET /v1/apps/projects/{project}/traffic?since=` | | `{ counted, since, until, edges: { from, to, environment, conns, bytes_in, bytes_out, resets }[] }`: the calls between the project's services on its private network since `since` (unix ms; default an hour ago; kept as the metrics are), one edge per caller (`from`), service called (`to`) and environment: the connections `from` opened, the bytes it sent (`bytes_in`) and got back (`bytes_out`, IP packets' bytes), and resets either way (a refused or broken-off connection). Only the project's own services, at both ends. `counted` false: the runtime doesn't count them (Fargate, Docker without network sandboxes), and there are none (README "Traffic between services") | read |
| `GET /v1/apps/projects/{project}/status-page/domain` | | `Domain` (404: none): the status page's own domain, where it answers besides `status-<slug>` | read |
| `POST /v1/apps/projects/{project}/status-page/domain` | `{ hostname: "status.acme.dev" }` (one name, no wildcard; one a page, a new one replaces it, pending again; 404 without a page; 409 when any service's, preview's or other page's domain has it) | 201 `Domain` (pending: a CNAME to `target`, the page's `status-<slug>` name, or the `_roll-challenge` TXT a custom domain takes) | write |
| `POST /v1/apps/projects/{project}/status-page/domain/verify` | | `Domain` (active once its DNS checks out, then its certificate as a custom domain's; pending ones are checked every minute) | write |
| `DELETE /v1/apps/projects/{project}/status-page/domain` | | 204 (the page answers only on `status-<slug>`; taking the page down removes it too) | delete |
| `GET /v1/apps/projects/{project}/preview-domain` | | `Domain` (404: none): the project's own preview domain, a wildcard its preview environments answer under by their `preview_host`; `tls` is `none` (plain HTTP until wildcard certificates, DNS-01, are issued here) | read |
| `POST /v1/apps/projects/{project}/preview-domain` | `{ hostname: "*.preview.acme.dev" }` (a wildcard; one a project, a new one replaces it; 409 when another project's previews or any service's domain has it) | 201 `Domain` (pending: the same CNAME, `target` its own, or `_roll-challenge` TXT a custom domain takes) | write |
| `POST /v1/apps/projects/{project}/preview-domain/verify` | | `Domain` (active once its DNS checks out, else pending with what DNS answered) | write |
| `DELETE /v1/apps/projects/{project}/preview-domain` | | 204 (its names answer nothing; the environments keep their labels for another) | delete |
| `POST /v1/apps/import` | `{ roll_toml }`, `{ compose }`, another platform's file (`{ render }` a Blueprint's render.yaml, `{ fly }` fly.toml, `{ railway }` railway.json or railway.toml, `{ heroku, procfile? }` app.json and its Procfile; read as roll.toml with `notes` on what isn't carried over) (each at most 1 MiB; one at a time), `{ repo, revision? }` (that roll code repo's root roll.toml, at its default branch's head unless a revision is named: a "deploy to roll" link), or `{ git, branch? }` (a public Git repository's root roll.toml by URL, at most 64 KiB, at its branch's head; https, no credentials, a public address). From a repo or a Git URL, an app that names only a `root` becomes that repository's source at that folder (a Git URL's following the branch it was read from), not an upload | `ProjectImport` (read, nothing made: checked as `roll up --all` checks it; 400 says what's wrong) | read |
| `GET /v1/apps/services?project=&deleted=&limit=&after=` | | `Service[]`, oldest first: every one, or with `limit` (1–500) or `after` (a service's id: the `X-Roll-Next-After` of the page before) a page of at most `limit` (100 when only `after` is given). A page with more after it answers the header `X-Roll-Next-After: <id>`, the `after` of the next page; the last page has none. Page by that header, never by counting rows. A scoped token pages over the services it can read and no others: roll apps asks the token about each service before it cuts the page, so its pages are full, the header only ever names a service it reads, and nothing says how many others lie between; 400 when `after` names no service (or, for a scoped token, one it can't read); `deleted=true`: `{id, project, name, deleted_at, purge_at}[]` (unix ms, newest first), the deleted services kept for a restore until `purge_at`, 48 hours after the delete, never paged | read |
| `POST /v1/apps/services` | `NewService` | 201 `Service` | deploy* (a repo or image source deploys production at once; write for an upload source) |
| `GET /v1/apps/projects/{project}/services` | | `Service[]` | read |
| `POST /v1/apps/projects/{project}/services` | `NewService` (`project` may be left out) | 201 `Service` | deploy* (as above) |
| `GET /v1/apps/services/{id}` | | `Service` | read |
| `PATCH /v1/apps/services/{id}` | `ServicePatch` | `Service` | write |
| `DELETE /v1/apps/services/{id}` | | 204: the service stops (pending deploys cancelled, instances removed) and is hidden, kept 48 hours for a restore with its environments, volumes, images, backups, domains, links and name; every other route of it is a 404. A deleted service's `DELETE` deletes it for good now (frees its name; its roll secrets folders as the caller); the prune sweep does after 48 hours (its folders as whoever deleted it). For good, when it had folders: 200 `{secrets: {deleted: [env], kept: [{environment, kept}]}}`, `kept` a folder the caller may not delete and why (the service goes either way) | delete |
| `POST /v1/apps/services/{id}/move` | `{ project, secrets?: "switch" }` (another project of the same owner; `switch`: its environments' project secrets become the target's) | `{ id, project, redeployed: { environment, deployment }[], failed: { environment, error }[], left_out?: string[] }` (`left_out`: link keys roll secrets didn't delete from the old project's folders, by environment, key and why; tried again at its next move or delete); 409 naming what ties it to its project (links either way, routes either way, routes there to its name, `roll://` references, a private network, running sandboxes, project secrets without `switch`), a service of its name or a preview label taken there; 403 for another owner's project, or a scoped token or session without admin on apps there (README, "Moving a service") | admin |
| `POST /v1/apps/services/{id}/transfer` | `{ project }` (a project of another owner) | 201 `Transfer { id, service, service_name, from_project, to_project, by, created_at, expires_at, state: "pending", decided_by, decided_at, offered? }`, pending for 7 days; 409 for a project of the same owner (move it), one already pending, or naming what holds it on its own side (routes to or from its project's services, a private network, running sandboxes, open preview environments, tokens that name it by its id). Nothing of the target project is checked or said here (README, "Moving to another owner") | admin |
| `GET /v1/apps/services/{id}/transfers` | | `Transfer[]`, newest first; `state` `pending`, `accepted`, `cancelled` or `expired` (pending past `expires_at`); a pending one's `offered: { source, environments: string[] }` is the service's source and environments | read |
| `GET /v1/apps/projects/{project}/transfers` | | `Transfer[]` offered to the project and from it, newest first | read |
| `POST /v1/apps/transfers/{tid}/accept` | | `{ id, project, transfer, dropped: string[], left_out: string[], domains: string[], paused: string[], source }`: the service is the target project's (on the service's owner node), stopped. `paused` is its environments, each paused until its new owner resumes it; `dropped` counts its links either way and names what was its own (logins, deploy hooks, followed tags, a Git URL's followed branch, bypass tokens, visitors' ways in, heartbeats, its instances' address tokens, a roll code repo source), `left_out` its `roll://` variables, a count of the links whose keys roll secrets didn't delete from the old project's folders (deleted there as the acceptor right after the write, their issued credentials ending at once; an accept the write refuses deletes none; the old side's `service.transfer_keys_left` names them and why) and a count of the old project's secrets, `domains` its custom domains, pending again until their new tokens' TXT records are in DNS, `source` what it deploys from now (a Git URL's environments follow no branch until given one). Nothing of the old owner's is named. Its open streams (log follows, `…/changes`, shells, tunnels) end, and a rollback restores no variables from before it. 409 when it isn't pending (accepted, cancelled, expired), the service moved or was deleted since, or something holds it (what holds it in the target project named; what holds it on its old owner's side, and tokens that name it by id, counted); 403 for a scoped token or session without admin on apps in the target project; an accept that failed after its write answers 5xx and is finished by accepting again, which answers this (409 once it's finished); until then resuming one of its environments is a 503 | admin on the target project |
| `POST /v1/apps/transfers/{tid}/cancel` | | `Transfer` cancelled; 409 when it isn't pending | admin on the service or on either project |
| `POST /v1/apps/services/{id}/restore` | | `Service`: a deleted service back as it was, its live deployments loaded again and its card placed on the canvas; 409 when it isn't deleted, 400 when its project is gone or goes meanwhile | deploy |
| `GET /v1/apps/services/{id}/activity?all=&before=` | | `Event[]` (`audit.*`, newest first, 200; `before`: older than that event's `seq`, the next page back): who changed what, never a value; `all=1`: every kind (deploys, failures, crash loops, alerts, domains, spend), the service's timeline | read |
| `GET /v1/apps/services/{id}/links` | | `Link[]` | read |
| `PUT /v1/apps/services/{id}/links/{kind}/{ref}` | `{prefix?, indices?, access?}` (`indices` and `access`: a search link's only, 400 on another kind: its key only for those index names or patterns (1–50, `tenant-*`), and `read` or `append`, create documents on exact names only (400 with a pattern); none: read and write documents. Roll search's keys route checks them again) | `Link` (a kind that makes a credential per link makes it here, once; setting the link again keeps it, unless its `indices` or `access` change: then a new key made with them replaces it and the old one is revoked; 409 for such a change once the link's keys are in a roll secrets folder, issued with the old ones: unlink and link again; 409 naming both when another link of the service gives one of its variables already: give it a `prefix`). On a service with a production, what changing production's code asks (README "Permissions and MCP": 403 without a fresh session, or without `reveal` on production as well) | write |
| `DELETE /v1/apps/services/{id}/links/{kind}/{ref}` | | 204 (revokes a credential the link made; first deletes, as the caller, the keys roll apps wrote for it in the service's roll secrets folders, never someone else's: 403 when roll secrets refuses, 409 naming the change request while one for those keys is open or their deletion needs approval, the link kept either way) | write |
| `POST /v1/apps/services/{id}/links/{kind}/{ref}/rotate` | `{ environment? }` (only that one redeployed; default: every environment that uses the link, not previews or one with data of its own) | `{ kind, ref, deployments: { environment, id, status }[], waiting: string[], live }`: a new credential made as linking makes one, stored in place of the old (sealed), the environments redeployed with it and followed until they're live. The old one is revoked once no deployment made before the rotation runs, is live or is still to go live in an environment that uses the link (its instances drained; `waiting`: the ones not redeployed, which keep it until their next deploy), and no template or instance there read the variables while it was current, by a pass every 10 s that survives a restart. A revocation that fails is tried again after a wait that doubles from 10 s to an hour, and never dropped until it works; the link's `revoking` counts those waiting, and one failing for an hour is `link.revoke_failed` (once) and a line in the log of each environment that uses the link. The rotation runs to its end even if the client goes away. 202 when a redeploy is still going or waits for an approval. 409 when a redeploy failed or couldn't start: the old credential is put back and still works, the new one is revoked once nothing runs with it; 409 before anything is made when a deploy of one of the environments would stop (another link that's gone, a `roll://` reference that doesn't resolve), naming it; 409 when the link changed meanwhile. A managed link whose keys are in an environment's roll secrets folder (a bucket's, a stream's, a search cluster's or a queue's, docs/apps/links-in-secrets.md) rotates there, as the caller (roll secrets' rotate of one of its keys: those sharing the credential rotate with it). Every such environment is checked before any rotates: 403 when the caller may not write its keys, 409 when they're gone (another service's keys for the resource are its own: roll secrets shares a credential only within one folder), and nothing changes. One roll secrets fails past the checks leaves the rest rotated and redeployed, and the 409 names it. Its old credential is retired through roll secrets' `retire_previous_now` as the caller once nothing made before the rotation runs there, and at the key's 7-day grace whatever runs (`credentials_ending` says so a day before). A `postgres` link's credential is the database's own role: its password is replaced at the database, so the old one stops working for new logins at once, its sessions from before end once nothing that may hold it runs, and a failed redeploy puts it back only when no redeploy went live with the new one (otherwise the 409 says the new one stays); 400 when another service links the database too, or `environment` names one while others use the link. 400 for a link with no credential of its own (`redis`, `nosql`, `service`) or an environment that doesn't use it; 404 for no such link. Audited as `audit.link.rotated` as soon as the new one is stored (the environments, never a value), and again with `rolled_back` when a failed redeploy puts the old one back | admin (its credentials; reveal on the resource, as linking it), and deploy unless `environment` names one other than production (none: every environment that uses it, production among them) |
| `GET /v1/apps/projects/{project}/notifications` | | `NotifyTarget[]` (the URL never returned, only its host) | read |
| `POST /v1/apps/projects/{project}/notifications` | `{ kind?: "webhook" \| "slack" \| "discord" \| "email" \| "pagerduty" \| "opsgenie", url, routing_key?, api_key?, region?, to?: "owner" \| "admins" \| "members" \| "author", events?, environments?, services?, previews?, escalate?: { after_min: number /* 5–1440 */; to: string /* another of the project's targets */ } }` (environments: names; services: names or ids, kept as ids; previews: default false; `email` takes no `url` but `to` (default `owner`): who of the project it mails, each a roll account at its own address, looked up in the project's memberships at each send (`owner` its owners, `admins` its admins and owners, `members` everyone with a role, `author` who started the deploy the event is about, when roll knows their account and they're a member then); at most 50 people an event, the highest roles first, and 200 people an hour a project (tests too; what's over it isn't mailed, said in its delivery and logged); 400 with a `url`, with `to` on another kind, for `to: "owner"` on a project without an owner, or where mail isn't set up; `pagerduty` takes its integration's `routing_key`, `opsgenie` its `api_key`, each sealed and never returned, and `region` `us` or `eu`, no `url`: the service's own API) | 201 `NotifyTarget` (+ `secret` once, for a webhook) | reveal for a webhook (its secret comes back), admin for email `to: "admins"` or `"members"` (it mails people, as a chat install posts as them), write for Slack, Discord, other email, PagerDuty and Opsgenie |
| `PATCH /v1/apps/projects/{project}/notifications/{nid}` | `{ events?, environments?, services?, previews?, escalate?, to? /* an email target's */ }` (given ones replace, the rest stay; null is a new target's default: the default events, every environment and service, no previews, no escalation; any other field 400: a new URL is a new target; `escalate.to` must be another of the project's targets with no loop back through theirs, 400 otherwise) | `NotifyTarget` (its URL and secret unchanged) | reveal (it can send a webhook more); admin with `to: "admins"` or `"members"` |
| `DELETE /v1/apps/projects/{project}/notifications/{nid}` | | 204 | write |
| `GET /v1/apps/projects/{project}/notifications/me` | | `MyNotifications & { member: boolean; targets: { id; to; host; events; environments; previews }[] /* those of NotifyTarget, nothing else */; project_environments: string[] }`: what the caller asked of the project's email (nothing set: everything, `updated_at` absent), whether they have a role on it, its email targets that reach them now, and the names of its services' environments to pick from (previews left out) (by `to` and their role; `author` ones when they start a deploy). The caller is the signed-in person (a member who isn't an admin too: the one route of these their session reaches, decided by their memberships' grant) or the person whose own token it is; the operator, or a token that's no one's, 400 (no person: the operator gets no project email) | read |
| `PUT /v1/apps/projects/{project}/notifications/me` | `{ none?: boolean, events?: string[], environments?: string[] }` (replaces; `{}` is everything again: what the targets send; `events` some of a target's event names, `environments` names, each at most 50; `none` with either is a 400) | as `GET` | read (it only narrows the project's email to the caller, never widens it) |
| `POST /v1/apps/projects/{project}/chat` | `{ install: string /* one of roll code's chat installs: chi_… */, channel: string /* its id there */, events?, environments?, services?, previews?, escalate? }` (the rest as a target's) | 201 `NotifyTarget` (`kind: "chat"`, `host` the platform and workspace): the project's events as cards in that channel, with buttons on `deploy.ready` (Approve where the environment asks for approvals, else Put live), `rollout.waiting` (Next step, Put it all live, Roll back) and `crash_loop` (Roll back); a press calls that route as the person who pressed, through the gate (README, "Answering from Slack or Discord"). 400 for an install that doesn't exist or that the caller doesn't administer (said the same way), or where chat isn't set up; 403 for a token (a person's call: signed in, or the operator); 409 past 20 targets. Edited, tested, listed and removed as any target | admin |
| `POST /v1/apps/projects/{project}/notifications/{nid}/test` | | `{ ok, code, error }` (sent now, not retried; an email target's that goes to more than the owner mails only the person asking, or the owners when no member asks) | write |
| `GET /v1/apps/projects/{project}/notifications/{nid}/deliveries` | | `Delivery[]`, newest first (50) | read |
| `GET /v1/apps/projects/{project}/alerts?state=&before=&limit=` | | `Alert[]`, newest first by the event that opened them, at most `limit` (1–100, default 100). `state`: `open` (the default: from the opening event until one closing its key, an `alert.resolved` or a live deploy for a failed one), `closed` (the project's history: each with its `closed_at`, kept 30 days) or `all`; anything else is a 400. `before`: only alerts opened before that event (the last one's `seq`: the next page; a page shorter than `limit` is the last) | read |
| `GET /v1/apps/projects/{project}/alerts/{aid}` | | `Alert`, open or closed (closed ones are kept 30 days, a project's newest 10,000 at most); 404 for another project's or a gone one. Open alerts are kept for as long as they're open, until their environment is deleted | read |
| `POST /v1/apps/projects/{project}/alerts/{aid}/ack` | | `Alert` acknowledged: its escalations stop (it stays open until it clears); again: as it is (who acknowledged first stays); 409 once it's closed, 404 for another project's; `alert.acked` and `audit.alert.acked` | write |
| `POST /v1/apps/projects/{project}/notifications/{nid}/deliveries/{did}/redeliver` | | `Delivery` (pending again from its first try, its id kept: a receiver that dedupes on `X-Roll-Delivery` sees one event); 409 while it's still pending, or for an on-call target's event of an alert a later event opened or closed since (it would undo it) | write |
| `GET /v1/apps/projects/{project}/drains` | | `LogDrain[]` (the URL never returned, only its host) | read |
| `POST /v1/apps/projects/{project}/drains` | `{ url, format?, sources?, environments?, services?, previews?, headers? }` or `{ bucket, prefix?, sources?, … }` or `{ search, namespace?, retention_days?, metrics?, sources?, … }` (`search`: a roll search cluster on the project's canvas, without url, headers, format or bucket: its own data stream `logs-roll.apps-<namespace>` (1–40 of a–z, 0–9 and `_`; random by default) made with roll apps' template and its retention (`retention_days` 1–3650, 30 by default), lines as ECS documents through `_bulk` `create` actions with a key minted for the drain that only appends to that stream, revoked with the drain (the stream stays until its retention ends); the drain has `cluster` and `stream`; 409 for an OpenSearch-flavor cluster; `metrics` (true by default, a search drain's only: 400 on any other): a second data stream `metrics-roll.apps.otel-<namespace>` with the same retention, which the key appends to as well, and each environment's finished minutes and each instance's as gauges through the cluster's OTLP intake (`/_otlp/v1/metrics`), with the app's own data points when `sources` has `metrics`; the answer has `metrics` and `metrics_stream`; `bucket`: a roll storage bucket on the project's canvas, without url, headers or another format: an `s3` drain with a key minted for it, write on the bucket asked of the caller, revoked with the drain; https, a public host, or `syslog+tls://host:port` for `format: "syslog"`, which takes no headers; for `format: "s3"`, `https://<endpoint>/<bucket>[/<prefix>]` with headers `aws-access-key-id`, `aws-secret-access-key` and optionally `aws-region`, nothing else; `sources` some of `runtime` (default), `http`, `build`, `audit`, `traces`, `metrics`; services by name or id; `headers` `{name: value}`, at most 10, sealed, never roll's own or `content-type`) | 201 `LogDrain` + `secret` once | reveal (its secret comes back) |
| `PATCH /v1/apps/projects/{project}/drains/{did}` | `{ sources?, environments?, services?, previews?, headers?, metrics? }` (given ones replace, `headers` all of them; a new URL or format is a new drain; a bucket's or a search cluster's drain keeps its key: `headers` is a 400 there; `metrics`: a search drain's minutes on or off, a 400 on any other; on, for a drain without a metrics data stream (made before metrics, or with `metrics: false`), makes the stream with 30 days' retention and swaps the drain's key for one that appends to both, the old one revoked a minute later) | `LogDrain` | reveal (it can send more out) |
| `POST /v1/apps/projects/{project}/drains/{did}/test` | | `{ ok, code, error }` (one line sent now, signed and with its headers, not retried; `code` null for syslog; a search drain with a metrics data stream is sent one data point too, `roll_apps_drain_test`, and the answer is both streams') | write |
| `DELETE /v1/apps/projects/{project}/drains/{did}` | | 204 | write |
| `GET /v1/apps/projects/{project}/limits` | | `SpendLimits` | read |
| `GET /v1/apps/projects/{project}/activity?service=&actor=&action=&before=&limit=` | | `Event[]`: the project's audit log, newest first, at most `limit` (1–200, default 50; anything else is a 400): its own changes (`audit.drain.added`, `.changed`, `.removed`, `audit.limits`, `audit.notification.added`, `.changed`, `.removed`, `audit.chat.bound`, `audit.signing.set`, `.removed`, with `service` "") and every service's it had when each was made (a service moved or deleted since stays in the project it was in). `service`: one service's (its id); `actor`: one person's or token's, as `data.actor` names them; `action`: a kind without `audit.` (`settings`), which also takes the kinds under it (`drain`: `drain.added`), lowercase letters, digits, `_` and `.` (else 400); `before`: older than that entry's `seq` (the last one's: the next page; a page shorter than `limit` is the last). Settings entries carry `data.changes` (`AuditChange[]`) | read |
| `GET /v1/apps/projects/{project}/usage?month=` | | `ProjectUsage`: a month's use (`YYYY-MM`, this one by default; 400 for a month to come) by service and environment at roll's prices, each service's previews as one row (`previews: true`), deleted services as one (`deleted: true`), most costly first; this month's projected to its end at the pace so far | read |
| `GET /v1/apps/projects/{project}/signing` | | `{ keys: string[], required: boolean, roll_key: string }` (none set: no keys, not required; `roll_key`: the P-256 public key in PEM that signs the project's builds' provenance, made the first time it's asked for) | read |
| `PUT /v1/apps/projects/{project}/signing` | `{ keys, required? }` (1–10 P-256 public keys in PEM, cosign.pub; `required` true by default) | `{ keys, required }` (with `required`, an image service's deploy needs its pinned digest's cosign signature by one of the keys, or fails before switching; roll's builds pass) | admin (which images may run) |
| `DELETE /v1/apps/projects/{project}/signing` | | 204 | admin |
| `PUT /v1/apps/projects/{project}/limits` | `{ alert_usd: number \| null, hard_usd: number \| null }` | `SpendLimits` (this month's alert and cap are decided again within 30 s) | admin (the hard limit pauses the whole project) |
| `GET /v1/apps/events?after=&limit=&latest=` | | `{ events: Event[], next }`: what happened to services, in order, after a cursor; `latest=1` (never with `after`: 400) answers no events and the newest cursor, for a reader that starts from now | read |
| `GET /v1/apps/services/{id}/changes` | | server-sent events: `ready`, then a `changed` (data `{}`) whenever a deploy moves, an instance wakes, sleeps or crashes, or someone changes the service; the page reads it again (on the owner, in memory; it carries nothing itself) | read |
| `PUT /v1/apps/services/{id}/registry` | `{ username, password, server? }`, or for an image on ECR `{ kind: "ecr", access_key_id, secret_access_key, region? }` (region defaults to the registry's; another is a 400) | `Service` (a private registry's login for an image source; sealed, never returned; an ECR key is exchanged for ECR's 12-hour token at a pull, user `AWS`, kept until it has an hour left and then fetched again for what runs) | write |
| `DELETE /v1/apps/services/{id}/registry` | | `Service` | write |
| `PUT /v1/apps/services/{id}/git-login` | `{ username, password }` (a deploy token, app password or access token as `password`; one line each), or `{ username, secret }` (the name of the project's secret that holds it, read from its production secrets at each fetch: a rotated token just works, nothing is kept here; or a reference `roll://production/…/KEY`, bound to the caller as production's runtime read and read as them at each fetch: 403 unless they may reveal it for the service, 400 for another environment's) | `Service` (a private Git repository's login for a Git URL source, bound to the URL's host: sent only there as Basic auth, dropped when the source moves to another repository; sealed, never returned) | write |
| `DELETE /v1/apps/services/{id}/git-login` | | `Service` | write |
| `PUT /v1/apps/services/{id}/github` | | `Service` (a Git URL service on roll's GitHub App's host connected to the installation that sees its repository: fetches use the installation's short-lived tokens, deploys post commit statuses and GitHub Deployments; 409 without the App or when no installation sees the repository; dropped when the source moves to another repository) | operator only (installations span tenants) |
| `DELETE /v1/apps/services/{id}/github` | | `Service` | operator only |
| `GET /v1/apps/services/{id}/environments` | | `Environment[]` | read |
| `PUT /v1/apps/services/{id}/environments/{env}` | `EnvironmentPut` | `Environment` | deploy*; with `variables_from` also reveal in that environment (it copies its values); sharing production's data (`data: "none"` or null on a new environment, or on one with data of its own, of a service that links data) is production's check: reveal on production too, a fresh session and roll secrets' reveal rule there (403 "sharing production's database with {env} … needs reveal on production as well as deploy", or `step_up_required`) |
| `GET /v1/apps/services/{id}/environments/{env}` | | `Environment` | read |
| `DELETE /v1/apps/services/{id}/environments/{env}` | | 204 | delete |
| `POST /v1/apps/services/{id}/environments/{env}/deploys` | `NewDeploy` (at most 64 KiB), a gzipped tar of a tree (`application/gzip`, `roll up`), or an image built elsewhere (`application/x-docker-image`: `docker save`'s archive, gzipped or not; at most the upload limit; its names are taken out before it's loaded, and it's tagged as a build's would be; on the fleet a CodeBuild run of its own loads and pushes it to the service's ECR repository) | 202 `Deployment`, with `variables_move: VariablesMove` when moving the environment's variables into roll secrets did something on the way (the caller's: `POST …/variables/move`'s, which a deploy goes on from whatever it says; an environment roll secrets doesn't hold stays quiet, a request that ended unapplied isn't asked again, and neither is a caller roll secrets refused, until the variables change or `POST …/variables/move` asks) | deploy*; admin with `X-Roll-Override: 1`; on production reveal there too for code from outside its source or another revision than its branch's head |
| `POST /v1/apps/services/{id}/environments/{env}/registry-login` | | `{ repository, url, username, password, expires_in, platform }`: a push login for the service's own package in roll's registry (`roll deploy --local-image`, README "An image built on your machine"): `repository` `<host>/<owner>/<project>/<service>`, under the roll code owner the project's namespace stands for (the owner its pulls trust); `url` the registry's base URL (`/v2/…` under it); `password` a registry token (`rlpk_…`) that pulls and pushes that one package for `expires_in` seconds (300), re-checked on every request; `platform` the one instances run on (`linux/amd64`), when the runtime says. The token only adds: it puts manifests under new tags (the same image again under its own tag is fine), and never moves or deletes a tag, deletes a manifest or links the package to a repo, so a staging environment's login can't touch what production runs. What it pushes shows as pushed by `apps-push:<service> (<who asked>)`. Audited as `audit.registry.login_made` with the environment, `repository` and `expires_in` (never the token). What's pushed is deployed through `…/deploys` as `{ image: "<repository>@sha256:…" }`. 404 when there's no such environment; 400 for a function; 409 `no_registry` when no image goes through roll's registry here | deploy*; `password` redacted without reveal (`roll deploy --local-image` then uploads the archive) |
| `GET /v1/apps/services/{id}/environments/{env}/deploys?before=&status=&actor=&q=` | | `Deployment[]`, newest first, 100 at most; `before` (unix ms, the last one's `created_at`): the next page; `status` (`queued`, `building`, `deploying`, `ready`, `active`, `inactive`, `failed`, `canceled`, `removed`), `actor` (exactly the deploy's) and `q` (in its message, or the start of its commit; 1–200) narrow it in the database, so a page is 100 matches | read |
| `GET /v1/apps/services/{id}/deploys?before=&status=&actor=&q=` | | `Deployment[]`: every environment's (previews' too), as above | read |
| `GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}` | | `Deployment` | read |
| `GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}/logs?follow=&tail=` | | `LogLine[]` or SSE (ends with the deploy: an `end` event, then the stream closes, so a follower stops instead of reading it again; a job's and a run's log end the same way) | read |
| `GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}/sbom` | | its image's SBOM, CycloneDX JSON (`application/vnd.cyclonedx+json`, as a download) from the same scan; 404 when it wasn't scanned, the SBOM was over 8 MiB, or the deployment was pruned | read |
| `GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}/provenance` | | its image's SLSA v1 provenance as roll built it, a DSSE envelope (`payloadType` `application/vnd.in-toto+json`, the statement base64 in `payload`, an ECDSA P-256 signature over its PAE): the source and revision, base images' digests, the plan, the Dockerfile's hash, the build variables' names, the image's digest as its subject; verify with the project's `roll_key` (`GET …/projects/{project}/signing`). 404 for an image roll didn't build (an image service's) | read |
| `GET /v1/apps/services/{id}/environments/{env}/checks/{check}/screenshot` | | a browser check's last failure as the page looked (`image/png`); 404 when none is kept ("Browser checks") | read |
| `GET /v1/apps/services/{id}/environments/{env}/checks/{check}/trace` | | its Playwright trace (`application/zip`, a download: `npx playwright show-trace`); 404 when none is kept | read |
| `POST /v1/apps/services/{id}/environments/{env}/deploys/{dep}/explain?again=` | | `Explanation`: why a failed deployment failed, read from its error, plan, steps and the newest lines of its build log and output (masked as they're written) by the model of the owner of the service's roll code repo (their own provider, else the server's within their cap; metered on their roll code usage as `explain`). Kept with the deployment and answered again without a model call, unless `again=1` (at most once a minute; one question a deployment at a time). 409 when it didn't fail, it was asked anew less than a minute ago or is being asked now, the service doesn't deploy from a roll code repo, the server has no model, or the owner has none or is past their cap; 503 when the model gave no answer | write |
| `GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}/vulnerabilities?severity=` | | `{ scan: ScanSummary \| null, vulnerabilities: Vulnerability[] }`: its image's known vulnerabilities, most severe first (then those with a fix), at most 2,000 (the counts are of all); `severity` keeps those at it or worse; a pruned deployment's list is empty, its counts kept | read |
| `GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}/commits` | | `DeployCommits`: what a repo deployment brings over the live one (for the live one: the one live before it), along its first parents, newest first, at most 50 | read |
| `POST /v1/apps/services/{id}/environments/{env}/deploys/{dep}/approve` | | 200 `{deployment, approved_by, needed, live, waiting?}`: a person's approval (signed in or the operator; a token's is 403) of a deployment waiting at `ready` where the environment asks for `approvals`, never its own author's (403); the one that makes the count puts it live (`live`: the new deployment), unless a freeze still stops it (`waiting` says why); 409 when the environment asks for none, it isn't waiting, or a newer deployment went live after it | deploy* |
| `GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}/source?path=` | | `{files: {path, bytes, link?}[], truncated}` (at most 10,000), or with `path` one file `{path, bytes, text?}` (`text` when UTF-8 and at most 1 MiB): a folder upload's files as deployed, kept until the deployment is pruned (never the environment a bundle carries, nor a file named as a secret's: `.env*`, keys, `.npmrc`…, counted in `hidden`); 404 for a repo's (its commit) or an image's; two reads at once a node | reveal |
| `GET /v1/apps/services/{id}/environments/{env}/function` | | `{files: {path, text}[], deployment: string \| null}`: a function's files as the environment's newest upload has them (one still building, else the newest that built; none before its first), for the dashboard's editor, which saves by uploading them to `…/deploys`; no files either when that upload isn't a function's (a service turned into one keeps its older folder uploads; told by its size before it's read); 400 for a service that isn't a function | reveal (as `…/source`: a key can be typed into its files, and a service turned into a function reads its older uploads here) |
| `GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}/output?path=` | | as `…/source`, for a static build's files as it serves them (read from its site's index); 404 for anything but a static build, or once it's pruned | read |
| `POST /v1/apps/services/{id}/environments/{env}/deploys/{dep}/pin` | | `Deployment` with `pinned_at`: never pruned (its image and build log stay, so its rollback stays instant), nor counted toward the kept ones; 409 once pruned; audited | write |
| `DELETE /v1/apps/services/{id}/environments/{env}/deploys/{dep}/pin` | | `Deployment`: pruned again as the kept ones are; audited | write |
| `POST /v1/apps/services/{id}/environments/{env}/deploys/{dep}/rollback` | `{ keep_variables? }` (default false: the variables come back as they were when it was live, each `roll://` reference with the maker it had then; one from a snapshot that kept none is bound to the caller as `PATCH …/variables` binds it, a 403 naming it when they may not reveal it; a template's variables its server holds (its users, passwords, database, vhost and node name) stay as they are, named in the entry's `kept`); a build waiting at `ready` goes live only while it's still what's next (409 once a newer deployment went live after it, while it's live or on its way there already, or while it waits for its leader's release); `X-Roll-Override: 1` puts a never-live `ready` build live during a freeze, or an older one back over a newer, audited; or `{ no_traffic: true, variables: {NAME: value} }`: a view of `dep` at its own URL with some of the environment's variables given values of its own (1–50 of its names, each ≤ 64 KiB; `variables` without `no_traffic`, or `no_traffic` without `variables`, is a 400): sealed, never listed, never put live (no `deploy.ready`), not counted toward what's kept, pruned a day after its URL was last visited; or `{ data: true, dry_run?, keep_variables? }`: [a rollback with its data](#a-rollback-with-its-data) | 202 `Deployment` (a view's `url` is its own); with `data`, 202 `DataRollback` (`dry_run`: 200 `DataRollbackPlan`) | deploy*; admin with `X-Roll-Override: 1`; with `data`, each database's restore route as the caller too |
| `PUT /v1/apps/services/{id}/environments/{env}/views/{name}` | `{ deployment: string, variables: {NAME: value} }` (`deployment`: the environment's active one or any earlier one with its image; `variables`: 1–50 of the environment's own names, each ≤ 64 KiB, never `ROLL_PREVIEW_KEY`) | 201 `View` made, or 200 `View` when one of that name is there with the same deployment and values; a [view](#views) of `deployment` on other values, shut in. 400: not a `pv-` environment, a name outside `[a-z0-9-]{1,40}`, a name the environment doesn't have, a worker's or a volume's deployment; 409 `name_taken`: the name runs another deployment or other values (delete it first); 409 `limit_reached`: the environment has 8 views; 409 `image_gone`; 409 without a code: this node's runtime can't shut a view in | operator only |
| `GET /v1/apps/services/{id}/environments/{env}/views/{name}` | | `View`; 404 when there's none of that name. Asking keeps it from the prune | operator only |
| `DELETE /v1/apps/services/{id}/environments/{env}/views/{name}` | | 204: gone, with its values and its instances; one that isn't there is a 204 too | operator only |
| `POST /v1/apps/services/{id}/environments/{env}/rollback` | `{ keep_variables?, from?: string /* the deployment the caller saw live */, data?: boolean, dry_run?: boolean }` | 202 `Deployment`: back to the deployment live before what runs, walking back through rollbacks (after B → A the next goes before A, never forward to B); 409 when there's none, and with `from` when that deployment isn't what's live any more or a rollback is on its way (so asking twice walks back once: a crash loop's card in chat sends it). With `{ data: true, dry_run? }`: [a rollback with its data](#a-rollback-with-its-data), 202 `DataRollback` (`dry_run`: 200 `DataRollbackPlan`) | deploy*; with `data`, each database's restore route as the caller too |
| `GET /v1/apps/services/{id}/environments/{env}/data-rollback` | | `DataRollback`: the environment's newest rollback with its data; 404 when it has had none | read |
| `GET /v1/apps/services/{id}/environments/{env}/push` | | `PushState[]`: the environment's `run.push` rules as they stand, read on the service's owner: each group's `lag` (records past its committed offset, on the partitions it has committed on: Kafka's rule, so 0 before its first delivery), `delivered`, `dead_lettered`, `last_delivered_at`, `failing_since` and `last_error` since that node began delivering, and `off` (why nothing is delivered) | read |
| `POST /v1/apps/services/{id}/environments/{env}/config/rotate` | | `Environment`: its runtime config gets a new read token (a leaked `ROLL_CONFIG_URL`); the old address reads until a deployment made after the rotation is live (of the service, or of its site's functions service), so a redeploy finishes it; audited as `audit.config.rotated`. 404 when it has no runtime config; 409 while the last rotation's old address still reads (redeploy first) | write |
| `POST /v1/apps/services/{id}/environments/{env}/template/rotate` | | `{ template, user, deployments: { service, environment, id, status }[], waiting: string[], live }`: a MySQL, MongoDB or RabbitMQ template's password for the user its links hand out, changed in its running instance (`docker exec`, the new password in a 0600 env file, never a command line), stored sealed where its variables are (its roll secrets folder as the caller once they moved; roll apps' own rows too when the folder opens a change request), and every service that links it in the environment redeployed with it and followed until they settle (`waiting`: those not redeployed, and why). MySQL keeps both passwords meanwhile (`RETAIN CURRENT PASSWORD`, then `DISCARD OLD PASSWORD`); MongoDB and RabbitMQ hold one per user, so a second user is made like the first (its roles; its tags and permissions), `app` and `app_2` in turn, and `user` names it. The old password (or user) is revoked by a pass every 10 s, on the service's owner, once no deployment made before the rotation runs, is live or is still to go live in a linked service there (its instances drained); a revocation that fails is tried again, waiting twice as long each time (an hour at most). A MongoDB or RabbitMQ service made before it had an app user gets one (MongoDB's `readWrite` on its database; RabbitMQ's every permission on the vhost and no tags, named `client` where the administrator is `app` or `app_2`) and links get it from then on; the administrator stays. Audited as `audit.template.rotated` with the new value's write (the user and the linked services, never a value). 202 while a redeploy is still going, waits for an approval or failed (`live` is true only when every redeploy is `active`). 400 for a service not made from a template; 403 when the caller may not redeploy a linked service there (deploy in production, write elsewhere), before anything changes; 409 when nothing is deployed or running there, when the server refused the new password (nothing changed), when storing it failed (undone at the server), while the last rotation's old password still waits (it names the linked services still running with it), or while roll changes the server's users for another reason (its app user after a deploy, the variables after a volume restore) | admin (its credentials), and what redeploying each linked service needs |
| `GET /v1/apps/services/{id}/environments/{env}/template/tables` | `?source=` | `{ template, tables: { database, name, kind, rows }[], cut }`: what a template database holds (README, "Data tab"), read in its live instance (woken first, as a shell's is; `docker exec`) as `roll_read`, the read-only account roll makes in a MySQL or MongoDB when a deployment goes live (its password the sealed `MYSQL_READ_PASSWORD`/`MONGO_READ_PASSWORD`, in the exec's 0600 env file, never a command line): MySQL's tables and views in every schema but its own (`kind` `table` or `view`, `rows` its `table_rows` estimate, none for a view, read fresh: `information_schema_stats_expiry = 0` in the session, not MySQL's day-old cache), MongoDB's collections and views in every database but `admin`, `config` and `local` (`rows` its `estimatedDocumentCount`), RabbitMQ's queues in its vhost (`database` the vhost, `kind` `queue`, `rows` its messages). At most 1,000, sorted (MySQL); `cut` says more were left out. 400 for a service not made from a template; 409 when nothing is deployed or running there, `roll_read` isn't in the server yet (a database deployed before it: redeploy), or the client didn't answer in 15 s. With `source` `pg:<ref>` (a roll Postgres the service links; `template`, the default, is the above), a linked Postgres' tables, views, materialized views and foreign tables in every schema but `pg_catalog`, `information_schema` and `pg_toast*` (and other sessions' `pg_temp_*`) that the reader may read (`has_table_privilege` `SELECT`, `USAGE` on its schema), from `pg_class` (`template` `postgres`, `database` the schema, `kind` `table`, `view`, `materialized_view` or `foreign_table`, `rows` its `reltuples` estimate, none for a view or a table never analyzed), sorted, at most 1,000 with `cut`: one fixed statement of roll's own, read as `…/template/query`'s `pg:` source reads (roll Postgres' own `POST /v1/endpoints/{id}/query` with `read_only`, in process and as the caller, so its gate decides it: `read` on the endpoint too), on the environment's own branch when it has data of its own. Not audited, as a template's tables aren't. 404 when the service links no roll Postgres by that ref; 403 when roll Postgres refuses the caller; 409 when it didn't answer | read (a Postgres' names reach the caller only through roll Postgres' own read-only route, at their own rights there) |
| `GET /v1/apps/services/{id}/environments/{env}/template/tables/{table}/columns` | `?database=` (a template's), or `?source=pg:<ref>&schema=` (a linked Postgres') | `{ template, columns: string[], fields: { name, type, nullable, primary_key, references?: { database \| schema, table, column } }[], cut }`: one table's columns in their order (MySQL, from `information_schema.columns`, a foreign key's from `key_column_usage`; the names reach the server as hex literals) or the top-level fields of a collection's first 100 documents in the order they first come (MongoDB; the server sends their keys and their values' BSON types only, `$objectToArray` and `$type`, never the documents), in `database` when it isn't the app's (`MYSQL_DATABASE`, `MONGO_INITDB_DATABASE`): the Data tab editor's completion and its table browser's headers, filters and links (README, "Data tab"). `columns` is `fields`' names (for clients from before them). Each field's `type` is the database's own words (MySQL's `column_type`, such as `int unsigned` or `tinyint(1)`; Postgres' `format_type`, such as `timestamp with time zone`; MongoDB's BSON types seen, `\|` between, null left out, `null` when it held only null); `nullable` (MongoDB: it held null, or a sampled document lacked it); `primary_key` (MongoDB: `_id`); `references`, when a foreign key on it references another column (MySQL's `database`, Postgres' `schema`, its table and column; one column of a composite key names its own; the first such key by name when several do; none on MongoDB). One statement on each SQL source. Read as `roll_read` in the live instance (woken first) as `…/template/tables` is, and not audited: it answers names, never rows, as `…/template/tables` does (review 27 decided so). At most 1,000; `cut` says more were left out. Empty for a table that isn't there. 400 for a name that's empty, longer than 256 bytes or holds a control character, a RabbitMQ, or a service not made from a template; 409 as `…/template/tables`. With `source` `pg:<ref>`, a linked Postgres' table's columns in `schema` (`public` when none; `database` is a 400 there, as `schema` is for a template) in `attnum` order from `pg_attribute` (no system column, none dropped), their types from `format_type`, `nullable` from `attnotnull`, the key and foreign keys from `pg_constraint` (`contype` `p` and `f`), every operator `pg_catalog`'s, `template` `postgres`, read as `…/template/tables?source=pg:<ref>` is: the table's and schema's names checked as above and sent as hex (`convert_from(decode('<hex>', 'hex'), 'UTF8')`), so nothing in one is SQL whatever the session's `standard_conforming_strings`. Its errors are that route's | reveal (a collection's field names can be its data, as a map keyed by email's are; a Postgres' names reach the caller only through roll Postgres' own read-only route, at their own rights there) |
| `POST /v1/apps/services/{id}/environments/{env}/template/query` | `{ query, limit?, format?, source? }`, `{ saved, limit?, format?, source? }` or `{ browse: { table, database?, schema?, sort?: { column, desc? }[], filters?: { column, op, value? }[], offset? }, limit?, format?, source? }` | `{ template, columns: string[], rows: any[][], cut: "rows" \| "bytes" \| null, limit, took_ms }`: `query`, or the saved query `saved` (its id, `…/template/queries`; run as it was saved and audited with `saved`; 404 when there's none; running it drops its links' kept results, so their next read runs it), or `browse`, one table read a page at a time (the Data tab's table browser, README "Data tab"): roll builds the read itself and runs it as a `query` runs (the same checks, bounds and audit, with `browse: true`; never kept in a person's history). `table` in `database` (a template's; the app's when none) or `schema` (a linked Postgres'; `public` when none), sorted by at most 3 `sort` columns, kept to the rows every one of at most 10 `filters` matches (`op` `eq`, `ne`, `lt`, `gt`, `contains`, `before`, `after`, `has_key`, `is_null`, `not_null`, `is_true` or `is_false`; `value`, at most 4 KiB with no NUL, for all but the last four; `before` and `after` take a date, `YYYY-MM-DD`, or a date and time, `YYYY-MM-DDTHH:MM[:SS[.ffffff]]` (`T` or a space; no time zone: the database's own, MongoDB's UTC), else a 400 (a day its month hasn't too), and the server writes it again from its digits: MySQL's `DATE'…'` or `TIMESTAMP'…'`, a linked Postgres' untyped constant, MongoDB's `{"$date": …}` to the millisecond; `has_key` takes a key a JSON object holds at its top: MySQL's `JSON_CONTAINS_PATH(col, 'one', path)` with the path `$."<key>"` (the key a JSON string) as a hex literal, a linked Postgres' `jsonb_typeof(col::jsonb) = 'object' AND col::jsonb ? key` (`pg_catalog`'s), MongoDB's `{"<field>.<key>": {"$exists": true}}`, where a key with a `.` or starting with `$` is a 400 (an array, a string or a number has no key, but MongoDB's path steps into arrays: an array matches when one of its objects has the key, or for a key of digits when it has that element); `is_true` and `is_false` are `IS TRUE` and `IS FALSE`, MongoDB's `true` and `false`), from row `offset` (at most 1,000,000), at most `limit` rows. Every column it names must be one `…/columns` answers for the table (read first; 400 naming one that isn't), and a MongoDB field starting with `$` is a 400. MySQL's names are backtick-quoted (each backtick doubled) and its values hex literals (`_utf8mb4 X'…'`, `contains` a `LIKE` with `!` escaping `%`, `_` and itself); a linked Postgres' names double-quoted (each `"` doubled), its values dollar-quoted constants with a tag the value doesn't hold (an untyped constant: it compares as the column's type), its operators and `strpos` `pg_catalog`'s (`contains` is `strpos(col::text, value) > 0`); MongoDB's a `find` with `filter` (`$and` of each; a value matches as its string, and as the number or ObjectId it spells), `sort` (a list of `[field, 1 | -1]`, in order), `skip` and `limit`, `contains` a `$regex` with every character a regex reads escaped. With `format`, the view's rows from `offset` as a download. With `format`, the answer is a file to download (`Content-Disposition: attachment`, `Cache-Control: private, no-store`): `csv` is RFC 4180 (the columns, then the rows, CRLF; every field quoted but a null, which is empty; MongoDB's other values their JSON; a field starting with `=`, `+`, `-`, `@`, a tab or a carriage return gets a leading `'`, so a spreadsheet never reads it as a formula, unless it's wholly a plain number such as `-12.50` or `+3e5`); `json` is this answer. A download holds up to 50,000 rows (`limit` 1–50,000, default all of them up to that) and 50 MiB of the client's output, written as they're read, never held whole. One whose run ends within its first 1 MiB of output is answered whole: an error is its status, and a CSV that was cut says so in its `X-Roll-Cut` header (`rows` or `bytes`, absent when nothing was left out) and in its last line, as a streamed one does (below). One past that streams, 200 from then on, and says how it ended last: JSON's `columns`, `cut` and `took_ms` come after `rows` (a MongoDB document that brings a new field after the first rows makes `columns` longer than the rows before it: their missing fields are null), and a CSV that was cut, or left out such a field (its columns are those it started with), ends with one line starting `# roll: ` saying so (no row starts with `#`: every field is quoted or empty). A field name in that line is the data's, so it's written so it can't end the line or start a cell: its control characters, `"`, `,` and `;` as `\u{…}` escapes, a `'` before one starting `=`, `+`, `-` or `@`, at most 100 characters. A streamed download's `cut` can also be `stopped`: its run ended before its rows did (it ran past 15 s, the client's transfer included, or failed), and what was read by then is the answer. The same checks either way: one read run in a MySQL or MongoDB template's live instance (woken first). The query reaches the client on its stdin (MySQL; in the exec's 0600 env file, never a command line) or in its script's environment (mongosh). MySQL takes one statement (a `;` only at its end) starting with `SELECT`, `WITH`, `SHOW`, `DESCRIBE`, `DESC`, `EXPLAIN`, `TABLE` or `VALUES`, with no `INTO OUTFILE`/`DUMPFILE`, `/*! … */`, `\` outside a string or `delimiter` (the client's own commands), run as `roll_read` (`SELECT, SHOW VIEW` on every schema and nothing else, `'roll_read'@'localhost'`, at most five connections: MySQL's own grants keep it read-only) with `--binary-mode` in a session with `transaction_read_only = ON` and `max_execution_time = 15000` (the server ends it at 15 s too), against `MYSQL_DATABASE` unless it names another schema; its values are strings or null (`--xml`: a NULL isn't the string `NULL`), binary ones as hex. MongoDB takes JSON: `{ find: <collection>, filter?, projection?, sort?, skip?, limit? }` or `{ aggregate: <collection>, pipeline }` with no `$out` or `$merge` anywhere, run as `roll_read` (`readAnyDatabase` alone, from 127.0.0.1) with `maxTimeMS` 15000, and `database` when it isn't `MONGO_INITDB_DATABASE`; values are relaxed Extended JSON, and `columns` every top-level field its documents have, in the order they first come (a document without one has null there). Without `format`, `limit` is 1–500, default 100; `cut` is `rows` when there were more, `bytes` when the client's output passed 1 MiB (the rows before it; it's cut in the instance), else null. Neither takes a control character (below U+0020 but tab, line feed and carriage return, and DEL). Stopped (killed in the instance) after 15 s. Every run that reached the server is audited as `audit.template.queried` (the template, how many rows and `cut`, or `failed: true`; never the query or the server's words, which can hold a value). Without `format`, a run by a person (signed in, or with their own token) is kept in their `…/template/history`, failed or not; a download, a link's read or a token of no one's keeps none. 400 for a query that isn't one of those (before anything runs, and not audited), a RabbitMQ (its queues are in `…/template/tables`), a service not made from a template, or the server's own error (its words: a syntax error, `Cannot execute statement in a READ ONLY transaction`); 409 when nothing is deployed or running there, `roll_read` isn't in the server yet (redeploy), or the query ran past 15 s With `source` `pg:<ref>` (a roll Postgres the service links, by its ref: the environment's own branch of it when it has data of its own, else its main one), `query` is SQL run through roll Postgres' own `POST /v1/endpoints/{id}/query` with `read_only` (a role made for it that reads the app's tables, as `roll_reader`: row-level security filters it, and Postgres refuses a write; one statement a call, a 400 otherwise; never parsed here), in process and as the caller, so roll Postgres' gate decides it as their own request (`read` on the endpoint; a caller roll can't act as, 403); `template` is `postgres`, values are strings or null, and a download is answered whole (roll Postgres' route answers whole), up to 50,000 rows and 50 MiB of cells, its cut in `X-Roll-Cut` and the CSV's last line. A `source` beside `saved` must be the saved query's own (400). 404 when the service links no roll Postgres by that ref; 403 when the caller may not read it there; 400 with Postgres' own words; 409 when it didn't answer. Audited the same, with `source`. | reveal (rows are data) |
| `GET /v1/apps/services/{id}/environments/{env}/template/history` | `?source=` | `QueryRun[]`, `{ id, query, at, rows: number \| null, failed, took_ms }` newest first: the caller's own last 50 runs of `…/template/query` in the environment (README, "Data tab"), each text sealed for its row and its person; `rows` is null when it failed, `took_ms` the whole run. Only the caller's: the person is the signed-in one or the one whose own token it is, never a name in the request, so no one (an admin either) reads another's. 403 `not_a_person` for a caller that's no person (the operator's token, a project's; rolld's gate answers a grant with none first). Kept per source: `source` (`template`, the default, or `pg:<ref>`) is whose runs these are, each text sealed for its source too. | reveal |
| `DELETE /v1/apps/services/{id}/environments/{env}/template/history` | `?source=` | `{ deleted }`: the caller's own runs there gone (no one else's); audited as `audit.template.history_cleared` with how many, never a text. Deleting the environment or the service deletes everyone's in the same write. 403 `not_a_person` for a caller that's no person. Only `source`'s (the template's by default). | reveal |
| `GET /v1/apps/services/{id}/environments/{env}/template/queries` | `?source=` | `SavedQuery[]`, `{ id, name, query, created_at, updated_at, version, source }` by name (`version` is 1 when it was saved and one more each time its text changes): the reads kept in the environment (README, "Data tab"), each text sealed for its row (a query can hold a value) `source`'s only: `template` (the default) or `pg:<ref>`, a linked roll Postgres' (README, "Data tab"); a saved query's versions, links and kept results go with it, and every route below takes it by its id whatever its source. | reveal |
| `POST /v1/apps/services/{id}/environments/{env}/template/queries` | `{ name, query, source? }` | 201 `SavedQuery` (`sq_…`): `name` 1–100 characters on one line; `query` checked as `…/template/query` checks one (400 for one that doesn't only read, past 16 KiB, a RabbitMQ or a service not made from a template), stored sealed; audited as `audit.template.query_saved` with its id, never its text. 409 `limit_reached` past 100 in the environment With `source` `pg:<ref>` it's kept for that linked roll Postgres: `query` is SQL, checked only for its length (Postgres keeps its runs read-only), 404 when the service links none by that ref; its links run it as their maker through roll Postgres' read-only route, and read only while their maker may still read that database there (asked on every read, a kept result's too). The 100 count every source's. | reveal |
| `PATCH /v1/apps/services/{id}/environments/{env}/template/queries/{q}` | `{ name?, query? }` (at least one) | `SavedQuery` renamed, its text changed, or both: a new `query` is checked as a save checks it (400 for one that doesn't only read) and sealed again for its row; its links follow its id, so they run the new text from then on. A text that differs from the one it had keeps that one as a version (sealed for its own row; the newest 50 a query) and makes the next `version`. Audited as `audit.template.query_changed` with the `version` it is now when the text changes (never the text), else `audit.template.query_renamed`. A new `query` for one with live links asks a session for a recent sign-in, as making a link does (403 `step_up_required`). 404 when there's none | reveal; admin too with `query` (what its links hand out: what making one takes) |
| `DELETE /v1/apps/services/{id}/environments/{env}/template/queries/{q}` | | 204; its links and its versions go with it; audited as `audit.template.query_deleted`. 404 when there's none | reveal |
| `GET /v1/apps/services/{id}/environments/{env}/template/queries/{q}/versions` | | `QueryVersion[]`, `{ id, number, created_at, created_by }`, newest first: the texts the saved query had before its edits (`sqv_…`, at most 50), `number` the version each was, written by `created_by` at `created_at`; never the text. 404 when there's no saved query | reveal |
| `GET /v1/apps/services/{id}/environments/{env}/template/queries/{q}/versions/{v}` | | `QueryVersion` and its `query`. 404 when there's none | reveal |
| `POST /v1/apps/services/{id}/environments/{env}/template/queries/{q}/versions/{v}/restore` | | `SavedQuery` with that version's text, changed as a `PATCH {query}` changes it (checked again; the text it had kept as a version; its links' kept results gone); audited as `audit.template.query_restored` with `from` (the version restored) and the `version` it is now. With live links, a session's recent sign-in, as a `PATCH {query}`. 404 when there's none | admin (as a `PATCH {query}`) |
| `GET /v1/apps/services/{id}/environments/{env}/template/queries/{q}/links` | | `QueryLink[]`, `{ id, saved, created_at, expires_at, created_by, reads, last_read_at, max_age, stale_from, stopped_at, stopped_reason }`, newest first: the saved query's links that haven't expired, never their tokens; `stale_from` is when the result its last read answered in place of an error was read (null when its last read was fresh); `stopped_at` is since when it reads for nobody because its maker can't any more, `stopped_reason` why (`service`: they may no longer make links to the query; `database`: they may no longer read its linked Postgres), both null while it reads (its maker is told through the project's notifications, `data.link_stopped`, once a day at most) | admin |
| `POST /v1/apps/services/{id}/environments/{env}/template/queries/{q}/links` | `{ days?, max_age? }` | 201 `QueryLink` and `path`, `/v1/apps/query-links/{id}/{token}` (`rlk_…`, shown once; only its hash is kept): a link that runs this saved query for whoever holds it, for `days` (1–90, default 7), its last result answering its reads for `max_age` seconds (0–86400, default 300; 0 keeps none); audited as `audit.template.query_link_made`. 404 when there's no saved query; 409 `limit_reached` past 10 live links to it | admin, and reveal before it's made (it hands rows to whoever holds it, and is shown once) |
| `DELETE /v1/apps/services/{id}/environments/{env}/template/queries/{q}/links/{link}` | | 204: the link reads nothing from now; audited as `audit.template.query_link_revoked`. 404 when there's none | admin |
| `POST /v1/apps/services/{id}/environments/{env}/redeploy` | `{ message?, closed?, expect_vars? }` (`closed` and `expect_vars` as `NewDeploy`'s); `Idempotency-Key` header optional (a retry with it answers the first call's redeploy; a key a deploy of another kind used is a 409, one that starts as roll's own do a 400) | 202 `Deployment` (trigger `settings`), with `variables_move` as a deploy's | deploy*; admin with `X-Roll-Override: 1` |
| `POST /v1/apps/services/{id}/environments/{env}/promote` | `{ from, message?, expect? }` (`expect`: a deployment id; 409 when `from`'s live deployment isn't it, checked against the read the promotion is made from) | 202 `Deployment` (trigger `promote`: `from`'s live image, no build, with `env`'s variables; `rollback_of` names the promoted deployment) | deploy*; admin with `X-Roll-Override: 1` |
| `POST /v1/apps/services/{id}/environments/{env}/hook` | | 201 `{ path }`: a new deploy hook, its path shown once (prefix the API's base URL; the token is `rlk_…` with a checksum, so secret scanning finds a leaked one); the old one stops working | admin (a standing credential that deploys); `path` redacted without reveal |
| `DELETE /v1/apps/services/{id}/environments/{env}/hook` | | 204 | admin |
| `POST /v1/apps/hooks/{id}/{env}/{token}?image=` | none, or a repository's push webhook (GitHub's or GitLab's `push` JSON) | 202 `Deployment` (actor `deploy hook`); for a Git URL service a push to the environment's branch deploys that commit (trigger `push`, the commit's subject as its message, keyed by the commit so a redelivery is the same deploy), and another branch, a deleted branch, a `[skip ci]` commit or GitHub's ping is 200 `{ ignored }`; `image`: another tag or digest of an image service's own repository, else 400; any token that isn't the live hook's is a 404. No API token: the URL is the secret (rolld's `RULES` let it through to the hook's own check; access lines log the route pattern, never the token). Each deploy is `audit.hook.deployed` in the activity, with the caller's address | none (the URL) |
| `GET /v1/apps/query-links/{id}/{token}?format=` | none (`format`, `csv` or `json`, is its only parameter: anything else is a 400) | the link's saved query's last result while it's younger than the link's `max_age`, or the query run now as `…/template/query {saved}` runs it, as `roll_read` (a linked Postgres' saved query: through roll Postgres' read-only route as the link's maker, answered whole; the link reads only while its maker may still read that database, asked on every read, a kept result's too: the same 404 otherwise), with the saved query's text as it is now: the answer (at most 500 rows and 1 MiB), or with `format` a file to download as that route's (up to 50,000 rows and 50 MiB, streamed past its first MiB), named after the saved query; `Age` (seconds) and `X-Roll-Result-At` (milliseconds) say when its rows were read; `Cache-Control: private, no-store`, `Referrer-Policy: no-referrer`. A result is kept (sealed for the link, on the service's owner's store) only when its whole run came within 2 MiB of the client's output and didn't fail; a bigger one runs every read. A kept result answers only the saved query's version that ran it. It goes when the saved query's text is changed or it's deleted, the link is revoked or expires, its environment goes, or the deployment key rotates; a run of a saved query changed while it ran keeps nothing. The saved query run in the Data tab is the admin's refresh (`refresh` is no parameter here): an answer that wasn't cut (`cut` null, not streamed) is each of its links' new kept result (those that keep one), one that was cut drops theirs, and one that failed leaves them. A read that would answer 409 (the database waking, unreachable or failing, or the link's last read still running) or 429 for the 2 s between runs answers the link's kept result instead, when it has one read in the last 7 days, however much older than `max_age`: with `Warning: 110 - "stale"` and `X-Roll-Stale: running | floor | unavailable` (why), JSON's `stale` the same, and `Age` and `X-Roll-Result-At` as ever; it's checked as a fresh read is (the maker, expiry, the version) and never refreshes what's kept. Kept results are at most 16 MiB in a project, the project's oldest going first, and 256 MiB in all, the biggest project's oldest going first past that. A run is at most one every 2 s a link (a kept result's read doesn't count), and a link answers at most 60 reads a minute, kept or run: past that, a 429 with `Retry-After` before anything else is read (no kept result answers it). It takes no query, limit or other saved query: the URL names one saved query, and its holder changes nothing about it. A link reads only while whoever made it (the operator, a token, a person) may still make it: roll-access is asked on every read whether they still exist and are allowed `admin` on the service there, outright, as their own request to list its links would be; a link from before makers were kept reads for nobody. Each read that runs is audited as `audit.template.queried` by `query link` with `saved`, the saved query's `version` that ran, and `link`; a kept result's read is audited with `kept: true` (and `stale`, why, when it was stale) once a minute a link, its `reads` the kept reads it stands for (this one and those since the link's last such entry); every read is counted in the link's `reads`. `HEAD` says whether the link is live (200, or the same 404) without running anything. 404 for anything but a live link (a maker who can't make it any more too; an expired one says so); 409 while the same link's last read still runs; a run that failed answers its status (400, 409, …) with `the saved query failed; its owner sees why in the Data tab`, never the server's words or the environment's name | the token in the URL (rolld's gate lets it through; secret scanning revokes a leaked one) |
| `GET /v1/apps/unsubscribe?t=` | | 200 `text/html`: what the link does and an Unsubscribe button, which POSTs it; it never acts (mail scanners open links). 400 `text/html` for a token roll didn't sign or that expired, said the same whatever is wrong: nothing is looked up before the signature checks | none (the token) |
| `POST /v1/apps/unsubscribe?t=` | `List-Unsubscribe=One-Click`, urlencoded or `multipart/form-data` (RFC 8058: what a mail program's one click sends; the page's button sends it too). The body isn't read: the token is the credential | 200 `text/html`: the token's person gets none of its project's email (`MyNotifications.none`) until they change it back; 400 `text/html` for a bad token (read up to 1 KiB). A signed-in person's session isn't looked up (a public route), so the page's plain form needs no CSRF header. Every apps mail has its person's link as `List-Unsubscribe: <…>` with `List-Unsubscribe-Post: List-Unsubscribe=One-Click`, and in its text: `t` is `base64url(person \n project \n "email" \n expiry ms) . hex(HMAC-SHA256(key, …))` (128 bits), the key derived from the sealing key (`ROLL_SECRET_KEY`), good for 90 days on any node, compared in constant time. No API token (rolld's `RULES` let it through); the link's base is `ROLL_CODE_PUBLIC_URL` when it's `https://` (RFC 8058); without one, mail carries no such link | none (the token) |
| `GET /v1/apps/services/{id}/environments/{env}/volume/backups` | | `Backup[]`, newest first (7 kept) | read |
| `POST /v1/apps/services/{id}/environments/{env}/volume/backups` | | 201 `Backup` (now) | write |
| `POST /v1/apps/services/{id}/environments/{env}/volume/backups/{bid}/restore` | `{ from?: string }` (another environment of the service, whose backup `bid` is: seeding staging from production; 404 for one it doesn't have). `bid` `latest`: its newest. Into a `pv-` environment, whatever the source, its own backups included: 403 unless roll previews said its preview is the repo's own code (README, "Templates in previews"); recorded, so `untrusted: true` deletes it later. A template preview, or a `pv-` environment ever seeded, has no backups to restore from (409), and a template preview where the node makes none (`ROLL_APPS_TEMPLATE_PREVIEWS=0`) none restored into (409) | `Backup` (the volume as it was; what's there now backed up first under this environment's name, except a template's preview, never backed up; the environment asleep meanwhile). A MySQL, MongoDB or RabbitMQ template's server is then set to this environment's variables once it runs on the restored files (its administrator and link user given their passwords; root signs in with this environment's password, else the backup environment's), by the pass every 10 s, tried again while it fails (8 tries at most; the backup environment's administrator is read once, at the restore, and kept sealed until then), and audited as `audit.template.converged` | delete (it replaces the volume's files); with `from`, reveal on that environment too (the gate decides it, an approval included); into production `from` another, reveal on production too (its files can be code) |
| `POST /v1/apps/services/{id}/environments/{env}/deploys/{dep}/cancel` | | `Deployment`: a queued or running deploy, or one waiting at `ready` for its leader's release (`release.state: "waiting"`), canceled; 409 otherwise | deploy* |
| `POST /v1/apps/services/{id}/environments/{env}/deploys/{dep}/rollout` | `{action: "advance" \| "all" \| "abort", share?: number /* the step the caller saw it held at */ }` | 202 `{deployment}`; 409 when it isn't waiting, and with `share` when it's held at another step by now | deploy* |
| `POST /v1/apps/services/{id}/environments/{env}/restart` | | 202 `Environment` (409 while nothing could start again: its variables can't be read, `notices`) | deploy* |
| `POST /v1/apps/services/{id}/environments/{env}/cache/purge` | `{ paths?, tags? }` (1–100 absolute paths, any query, a trailing `*` a prefix; 1–100 tags its answers carried, any case; neither: everything) | `{ purged }`: how many kept answers went (on-demand revalidation, "Public traffic"); a Next app's shared cache too (everything emptied, or those tags and the paths' own expired) | deploy* |
| `POST /v1/apps/services/{id}/environments/{env}/instances/{name}/restart` | | `Environment` (a web service's: a fresh instance answers before this one drains; 404 for no such instance, 409 if the fresh one didn't start: this one keeps serving) | deploy* |
| `POST /v1/apps/services/{id}/environments/{env}/sleep` | | `Environment` (409 while what runs couldn't start again: on Fargate, kept while its variables can't be read) | deploy* |
| `POST /v1/apps/services/{id}/environments/{env}/data/reset` | | `{ emptied: string[] /* the template services whose preview was emptied */, seed: "due" \| null /* the environment's seed, due again for its next deploy that goes live (null: it has none) */, notes: string[] }`: roll previews' reset of a preview's data (README "A preview's first-deploy command"). Each template preview of the environment's (a linked template's ephemeral environment of its name) deleted, its instances then its volume, and made again as at its making: an empty volume, new sealed passwords, deployed. One a reset made that no deployment of the project's other services in that environment took since is empty already: kept, and listed in `emptied` (so a reset per service that links it empties it once). A seed under way is cancelled first (`cancelled`, its job stopped), and the seed due from here waits for the template previews the reset leaves. Safe twice; 200 with nothing emptied when it has none. 400 for an environment that isn't a preview's (`pv-`, ephemeral); 409 while its seed's job runs in a process that stopped or lost the service (until its new owner ends it), or while a template preview on another node is emptied there (ask again) | write (a preview's data only: any writer, who could delete the environment anyway) |
| `POST /v1/apps/services/{id}/environments/{env}/preview-seed` | | `{ seed: "due", now: boolean /* it runs now; false: after the next deploy that goes live */ }`: a preview's seed run again (README "A preview's first-deploy command"). A `failed` or `cancelled` one (or a `skipped` one, now that it has a command, no volume and no linked database left out) is set `due` again, a compare-and-set from what was read (a data reset's time kept, so it waits for what the reset leaves); it runs now when the live deployment is the one it would run from (live, awake, none on the way, no change since it went live), else after the next deploy goes live. One already `due`: 200, nothing changes (`now: false`). 400 for an environment that isn't a preview's (`pv-`, ephemeral); 409 when the service has no `preview_seed` (or its data is its own volume), while a template database it links was left out at the deployment's cap ("a linked database was left out at the deployment's cap", naming it; its preview's next deploy or a data reset tries again), before its first deploy went live, while the seed runs, or once it succeeded (a data reset runs it again, on fresh data) | write (the repo's own command in a preview: any writer, who may run any job there) |
| `POST /v1/apps/services/{id}/environments/{env}/wake` | | `Environment` | write (it starts compute someone pays for; a visitor's request wakes a public environment through the proxy, not this route) |
| `GET /v1/apps/services/{id}/environments/{env}/variables` | | `Variables` (values masked) | read |
| `GET /v1/apps/services/{id}/environments/{env}/advice` | | `{ days: 7, minutes, advice: { kind: "memory" \| "cpu" \| "max_instances" \| "min_instances", message, set: { run: Partial<Run> } /* the PUT …/environments/{env} body that acts on it */, saving_usd_month?: number }[] }`: what its last week of minutes says (memory past 85% of its limit, CPU past 90% in its busiest minutes, requests turned away at max_instances, warm instances idle 80% of the time); nothing before an hour of running | read |
| `GET /v1/apps/services/{id}/environments/{env}/pending` | | `{ variables: { added, removed, changed } \| null, run: string[], secrets: boolean \| null }` (secrets: the project's secrets changed since, by roll secrets' digest; null without one): what the next deploy changes (names, never values; variables against the snapshot kept at the live deployment's switch, null without one; run: fields the service sets that the live deployment doesn't run with). Links and project secrets move `needs_deploy` too, unnamed | read |
| `GET /v1/apps/services/{id}/environments/{env}/variables/values` | | `{[name]: value}`, never a sealed variable (nor a reference that reads one); 403 naming them when some come from roll secrets and roll secrets wouldn't show them to the caller (`SecretSource::may_reveal`: each key read as the caller, its base, imports and `${env.KEY}` references only as far as they may reveal), never a partial answer | reveal |
| `PATCH /v1/apps/services/{id}/environments/{env}/variables` | `{set?: {[name]: value}, unset?: string[], seal?: string[], files?: {[name]: path \| null}, runtime_only?: {[name]: boolean}, copy_from?: string, copy?: string[]}` (`copy_from` with `copy`: those names' values from another environment's own variables, set here as `set` sets them; 400 for a sealed one or one it lacks; reveal on `copy_from` too. set, then unset, then seal: names set here or already set; 400 for another; nothing unseals, a new value stays sealed. `files`: kept as a file at an absolute path in its instances, not in their environment, from the next deploy (0444; at most 20; not under `/proc`, `/sys` or `/dev`, no `..`; two can't share a path; null puts it back; unsetting a variable drops its file; 400 otherwise; on Fargate the deploy fails for now). `runtime_only`: true gives it to its instances only, never a build's steps (from the next deploy; one of its own variables, else 400); false gives it to builds again; unsetting drops it. A value `roll://ENV[/folder…]/KEY` is read from roll secrets at each deploy as whoever set it (bound to them when it's set; a 403 unless they may reveal it for the service now): its own environment's, set by someone who may deploy there, as the service's runtime read (sensitive keys too) while they may still reveal it; anyone else's only as they may read it. One of its own environment's kept before makers were is bound to whoever the audit log says set it, else read as the service until 14 days after the upgrade (the environment's `notices` say so), then refused | `Variables` | deploy*; on production reveal there too (a variable can steer what it runs) |
| `POST /v1/apps/services/{id}/environments/{env}/variables/move` | | `VariablesMove`: the environment's plain variables written into the service's own roll secrets folder, `/services/<service id>`, as one change made as the caller (roll secrets' `write` there, by their grant; never the operator's for them), each sealed one as a `sensitive` key; on a protected environment or under a folder policy, a change request opened as them (`requested`: the variables stay roll apps' until it's applied, which the next call or deploy notices). `kept` names what stays roll apps' own, with why: `${{ … }}` and `roll://` references, files, runtime-only ones (another service's `${{ <this>.NAME }}` and a link to a template's database read the folder too). Written, they're read from the folder (`moved`); roll apps' sealed copies are deleted when an instance's variables next resolve from it (`folder`), and from then a plain variable `PATCH …/variables` sets (a new one, or one only the folder has) is written there as the caller (403 when roll secrets refuses them; `request` in the answer when it opened a change request), an unset deletes it there. 403 when roll secrets refuses the move, in its words (no value), with the variables untouched (deploys by that caller then don't ask again until the variables change or this is called); 400 for a preview's environment; 409 where roll secrets doesn't hold the environment for the service. Audited as `audit.variables.moved`, `.move_requested` or `.move_refused` (names, never a value) | deploy* |
| `GET /v1/apps/services/{id}/environments/{env}/diff?from=` | | `{from, to, variables: {missing: {name, sealed}[], extra: string[], differ: string[] \| null}, settings: {field, from, to, put}[]}`: how `env` differs from `from` (Railway's environment sync), never a value. `variables`: its own variables' names, `differ` null for a token without reveal on both; `settings`: `run.*`, `wait_for_ci`, `follow_tag`, `redeploy_on_secrets`, `traces`, `vitals`, `report`, `egress`, `allow_ips`, `rate_limit`, `firewall`, `headers`, `routes`, `pages.*` (whether each has its own), each with the `PUT …/environments/{env}` body that makes it `from`'s. A token needs read on `from` too (403) | read |
| `GET /v1/apps/services/{id}/environments/{env}/logs?follow=&tail=&since=&before=&instance=&deployment=&stream=&level=&where=&q=&http=&status=&min_ms=&by=` | | `LogLine[]` or SSE; `before` (unix ms) reads back to a time (not followed), `instance`/`deployment`/`stream` narrow it (followed too), `level` keeps lines at that level or worse (a line that says none isn't; 400 for another word), `where` keeps lines whose JSON or logfmt fields say all its terms (`level:error user_id:42`, `key:*`, `-key:value`, `a.b:x`, quoted values; at most 10; 400 for one that isn't `key:value`), `X-Roll-Search-Truncated: 1` when a read back stopped short; `http=1`: the proxy's access log (`stream: "http"`, text `AccessLine`), `status` (`500`, `5xx`, `400-499`), `min_ms` and `by` (one reason, or `any`: every answer roll gave itself) filtering it | read |
| `GET /v1/apps/services/{id}/environments/{env}/slo` | | `SloReport`: its objective (the live deployment's `run.slo`, else the service's) against its window: per indicator the total, the failures, the share that met it and the budget left (1 untouched, below 0 spent); minutes for the last week, hours before (an hour's latency fails whole when its slowest minute did); `burning`: the burn alert firing now; `{ slo: null }` without one | read |
| `GET /v1/apps/services/{id}/environments/{env}/metrics?minutes=&format=` | | `Metrics`; `format=prometheus`: the last finished minute as Prometheus text (`roll_apps_requests_per_minute`, `…_errors_per_minute`, `…_latency_ms{quantile}`, `…_cpu_seconds_per_minute`, `…_memory_bytes`, `…_instances`, `…_cold_starts_per_minute`, `…_cold_start_ms`, labelled `service`, `service_id`, `environment`) | read |
| `GET /v1/apps/services/{id}/environments/{env}/routes?minutes=` | | `RouteStats` (with `deployments` and `instances`: the same requests by the deployment and the instance that answered, the busiest 50 of each) (the last 5–60 minutes, default 60): the access log grouped by method and route, id-like segments `:id` and no query; the busiest, the most 5xx and the slowest (5 requests or more), each at most 50 | read |
| `GET /v1/apps/services/{id}/environments/{env}/errors?minutes=` | | `{ minutes, groups: { fingerprint, kind: "python" \| "java" \| "node" \| "go" \| "ruby" \| "php" \| "dotnet" \| "rust" \| "elixir" \| "line", title, count, first_seen, last_seen, instances, sample }[], scanned, cut }`: the environment's errors from its log (5–10,080 minutes, default 1,440), each instance's stack traces joined from their lines and grouped by their error and first frames (line numbers, addresses and ids taken out), error lines with no trace by their message the same way; the most frequent first, at most 50, `sample` the newest whole (at most 8 KiB); at most the newest 100,000 lines read (`cut`) | read |
| `PATCH /v1/apps/services/{id}/environments/{env}/errors/{fingerprint}` | `{ state: "open" \| "resolved" \| "muted" }` | `{ fingerprint, state }`; 404 for one the environment never had | write |
| `GET /v1/apps/services/{id}/environments/{env}/forms` | | `{ name, submissions, last_at }[]`: a static site's forms with submissions kept | read |
| `GET /v1/apps/services/{id}/environments/{env}/forms/{form}/submissions?limit=&before=` | | `{ id, created_at, fields: { name, value }[] }[]`, the newest first (limit 1–200, default 50; `before` a submission's id: the page after it); each read is `audit.forms.read` | reveal (what people sent) |
| `DELETE /v1/apps/services/{id}/environments/{env}/forms/{form}/submissions/{sub}` | | 204; `audit.forms.deleted` | delete |
| `GET /v1/apps/services/{id}/environments/{env}/app-metrics?minutes=` | | `{ minutes, step_minutes, series: { name, kind: "gauge" \| "sum" \| "histogram", unit, attrs: {key, value}[], shows: "value" \| "per_second" \| "mean", points: [ms, number][] }[], cut }`: what the app's OpenTelemetry SDK sent as metrics (5–10,080 minutes, default 60), each series (a name and its attributes; at most 50, the busiest first) at most 60 points: a gauge's last value, a cumulative counter's rate a second, a histogram's mean | read |
| `GET /v1/apps/services/{id}/environments/{env}/vitals?minutes=` | | `{ minutes, samples, metrics: { lcp?, inp?, cls?, fcp?, ttfb?: { p75, rating: "good" \| "needs-improvement" \| "poor", samples } }, routes: { route, samples, metrics }[], cut }`: what visitors' browsers measured with `vitals: true` (the last 60–10,080 minutes, default 1,440), p75s rated by web.dev's thresholds, overall and for the 20 routes with the most page loads | read |
| `GET /v1/apps/services/{id}/environments/{env}/csp-reports?minutes=` | | `{ minutes, on, groups: { directive, blocked /* an origin, a scheme (`data:`), a keyword (`inline`, `eval`) or `other` */, path /* the document's, ids folded as `:id`, and so is a segment with `@` or `.` or one that looks random */, disposition: "enforce" \| "report", count, first_seen, last_seen }[] }`: what browsers reported to `/__roll/csp` with `csp_reports: true` about the environment's own pages (a report naming a document on another host is dropped), grouped, for the groups seen in the last 60–10,080 minutes (default 1,440), the most frequent first (each count since its first report); at most 500 groups an environment, kept as long as its logs | read |
| `GET /v1/apps/services/{id}/environments/{env}/analytics?minutes=` | | `Analytics` (the last 60–10,080 minutes, default 1,440): visitors and page views from the access log, no script or cookie | read |
| `GET /v1/apps/services/{id}/environments/{env}/fetch?path=&head=&deployment=` | | `{ status, url, headers: { content-type?, content-length?, location?, cache-control?, x-roll-by? }, body: string /* text, at most 256 KiB */, truncated }`: one of its pages (`path`, default `/`) read through its own proxy past its gates (sign-in, password, token, allow list, firewall), as roll's scheduled calls go; `head` a HEAD; `deployment` that deployment's own answer; 30 s at most (503 past it); on the environment's owner | reveal |
| `POST /v1/apps/services/{id}/environments/{env}/fetch` | `{ method?: "GET" \| "HEAD" \| "POST" \| "PUT" \| "PATCH" \| "DELETE" \| "OPTIONS" /* GET by default, any case */, path?: string /* on the environment, with its query; / by default */, headers?: { [name: string]: string } /* at most 50, each value ≤ 8 KiB; never Host, Content-Length, a connection header or x-roll-* */, body?: string /* text, at most 1 MiB; none with GET or HEAD */ }` | `{ status, url, headers: { [name]: string } /* every header of the answer, at most 50, repeated ones joined by ", " */, body: string /* text, at most 256 KiB */, truncated, took_ms }`: a request of the caller's own (a function's "Send a request", Cloud Run's Testing tab), sent as `GET …/fetch` reads a page: through the environment's own proxy in process, past its gates, with `User-Agent: roll-fetch/1.0` unless it names one. Only a path is taken, never a host or a URL: nothing is dialled, so it reaches the environment and nothing else. 400 for another method, a path that isn't one (`//host`, a URL), a header it may not set or a body with GET; 413 for a body over 1 MiB; 30 s at most (503 past it); on the environment's owner. Every request sent is audited as `audit.fetch.sent` with its method, its path without the query string and the status it got, never its headers or body | reveal (its answer is read past the gates, and it can change what the app holds, as a visitor past them could; reveal already reads the environment's variables, which is more than any request to the app) |
| `POST /v1/apps/services/{id}/environments/{env}/visit` | `{ to, state }` (`state`: the SHA-256 the environment's host sent with its redirect, `?state=`: the ticket opens only in the browser holding that state's cookie; 400 without it) | `{ url }`: a one-use ticket (a minute) into a sign-in-gated environment for the person signed in, as the URL that opens `to` (a URL at one of its names: its generated hostname or an active custom domain; 400 otherwise, and for an environment without `access.signed_in`); the dashboard's `/dashboard/apps/visit` asks for it and goes on | a person signed in only (403 for a token); rolld's gate lets in only admins until roll apps serves users |
| `GET /v1/apps/services/{id}/environments/{env}/visitors` | | `{ id, who, how, entry, since, until }[]`: who's signed in to a gated environment now, newest first (at most 500): `who` a provider's verified email or a roll person's id, `how` `"github" \| "google" \| "sso" \| "roll"`, `entry` the `access.sso` entry that let a provider's visitor in | read |
| `DELETE /v1/apps/services/{id}/environments/{env}/visitors/{visitor}` | | 204: that session ends now (`visitor` is its `id`; they sign in again to come back); 404 when none; audited (`audit.visitor.signed_out`) | write |
| `GET /v1/apps/services/{id}/environments/{env}/traces?minutes=&min_ms=` | | `{ minutes, traces: TraceSummary[], cut }`: recent traces (5–10,080 minutes, default 60), newest first, at most 100; `min_ms` keeps the slower ones | read |
| `GET /v1/apps/services/{id}/environments/{env}/traces/{trace}` | | `{ trace, spans: Span[] }` in start order (the last week's); 404 when none | read |
| `GET /v1/apps/services/{id}/environments/{env}/profiles?type=&minutes=&deployment=&format=` | | `Profiles`: the profiles its instances pushed (`run.profiling`) over the last minutes (5–10,080, default 60), merged: `type` `cpu` (default; nanoseconds, added up) or `heap` (bytes in use, averaged over the snapshots merged: a gauge), one deployment's or all, the newest 600 of them at most (`cut`). `format=pprof`: the merge as a gzip'd pprof (`application/octet-stream`) for `go tool pprof`, marked `x-roll-outside: true` for a preview environment as the JSON is `outside`; 400 for another type or format | read |
| `GET /v1/apps/services/{id}/environments/{env}/usage?days=` | | `Usage` | read |
| `GET /v1/apps/services/{id}/environments/{env}/runs` | | `CronRun[]` | read |
| `POST /v1/apps/services/{id}/environments/{env}/runs` | | 202 `CronRun` (run now) | deploy* |
| `GET /v1/apps/services/{id}/environments/{env}/runs/{run}` | | `CronRun` | read |
| `GET /v1/apps/services/{id}/environments/{env}/runs/{run}/logs?follow=&tail=` | | `LogLine[]` or SSE (ends with the run, then `end`): its container's lines (named by the run's id) | read (they're the environment's log's lines) |
| `POST /v1/apps/services/{id}/environments/{env}/runs/{run}/cancel` | | `CronRun` (409 unless it's running) | deploy* |
| `GET /v1/apps/services/{id}/environments/{env}/files?path=&instance=` | | `application/x-tar`: what's at the absolute `path` in the instance (a shell's, or `instance`), `X-Roll-Instance` naming it; 400 for a relative path, 409 when the runtime couldn't copy | admin (files hold what the app keeps, its secrets too) |
| `PUT /v1/apps/services/{id}/environments/{env}/files?path=&instance=` | a tar (at most 100 MiB) | `{ instance, path }`: its files written under the directory `path` | admin (what's written runs next) |
| `GET /v1/apps/services/{id}/environments/{env}/shell?instance=&cols=&rows=&console=&command=&cpu=&memory_mb=&deployment=` | WebSocket | a terminal: binary both ways, text `{"resize":[cols,rows]}`; `console=true` makes it a fresh container of the live deployment (or, with `deployment`, of another kept one's image and settings) running `command` (a login shell without one), sized by `cpu` (0.25–8) and `memory_mb` (256–16384), removed when it closes (`command`, `cpu`, `memory_mb` without `console`: 400) | admin (a shell runs anything with the environment's variables, as agents' shells) |
| `GET /v1/apps/services/{id}/environments/{env}/exec?instance=` | WebSocket | a command streamed in the instance a shell would get (or `instance`), as the SSH listener runs `ssh`, `scp`, `sftp` and `rsync`: the first text message is `{ command?: string /* sh -c; none: a login shell; at most 16 KiB */, tty?: boolean, cols?, rows? }`; then binary messages are its stdin, text `{"eof":true}` closes it, `{"resize":[cols,rows]}` resizes a terminal and `{"signal":"INT"}` (`HUP`, `TERM`) signals the command. What it writes comes as binary messages whose first byte is the stream (1 stdout, 2 stderr; a terminal's all 1), and it ends with text `{"exit": number \| null}` (null: no code, killed), or `{"error"}` when it didn't start. Ends when the client goes, after 10 idle minutes or 8 hours, and a command still running then gets SIGHUP, then SIGKILL 5 s later (its processes carry `ROLL_EXEC_SESSION`, by which they're found); each one is `audit.exec.opened` when it starts and `audit.exec.session` when it ends (who, the instance, the address, start and end, bytes each way, `tty`, `exit`, whether a command was given; never the command). One of the environment's 8 shell places, at most 4 of them a signed-in person's (409 `limit_reached`); 403 under roll secrets' reveal rule, as a shell | admin (a shell runs anything with the environment's variables, as agents' shells) |
| `GET /v1/apps/services/{id}/environments/{env}/tunnel?port=` | WebSocket | one TCP connection to the web service's own port, or with `port` another port of the app (a debugger's; reached inside its instance by a relay in its network namespace, published or not), binary both ways (`roll apps proxy`); wakes an instance and holds it while open; at most 20 per environment (409). One whose client has paused (a dump somebody stopped for a while) keeps the instance awake and counts among the 20 all the same; 409 for a worker, a cron service or a static site | admin (it reaches the port past the allow list, access and maintenance) |
| `POST /v1/apps/services/{id}/environments/{env}/shell/sessions` | `{ instance?, cols?, rows?, console?, command?, cpu?, memory_mb?, deployment? }` (a console as on the WebSocket; `deployment`: another kept deployment's image and settings, 404 another environment's, 409 never built or cleaned up) | 201 `{ id }` (a shell over HTTP: the dashboard's terminal) | admin (a shell runs anything with the environment's variables, as agents' shells) |
| `GET /v1/apps/services/{id}/environments/{env}/shell/sessions/{sh}/screen` | | SSE: base64 chunks (the scrollback first), then `event: closed` | admin (a shell runs anything with the environment's variables, as agents' shells) |
| `POST /v1/apps/services/{id}/environments/{env}/shell/sessions/{sh}/keys` | `{ data }` (base64, at most 64 KiB) | 204 | admin (a shell runs anything with the environment's variables, as agents' shells) |
| `POST /v1/apps/services/{id}/environments/{env}/shell/sessions/{sh}/resize` | `{ cols, rows }` | 204 | admin (all of a shell session is) |
| `DELETE /v1/apps/services/{id}/environments/{env}/shell/sessions/{sh}` | | 204 | admin (what closes an admin's shell is admin) |
| `GET /v1/apps/services/{id}/environments/{env}/jobs` | | `Job[]`, newest first | read |
| `POST /v1/apps/services/{id}/environments/{env}/jobs` | `{ command, timeout_s?, tasks?, retries?, parallelism?, cpu?, memory_mb? }` (`cpu` 0.25–8 and `memory_mb` 256–16384: each task's container at that size, metered at it, Heroku's `run --size`; unset, the service's; tasks 1–100: that many containers, `parallelism` at a time (1–10, default ten or fewer tasks: a node's job containers are shared), each with `ROLL_TASK_INDEX` and `ROLL_TASK_COUNT`; `retries` 0–5: a failed or timed-out task tried again in a fresh container with `ROLL_TASK_ATTEMPT`, as a cron run's retries wait, never after a cancel or once another deployment is live; the job fails on the first task that does in the end) | 202 `Job` | deploy*; on production reveal there too (a command of the caller's choosing with its values) |
| `GET /v1/apps/services/{id}/environments/{env}/jobs/{job}` | | `Job` | read |
| `GET /v1/apps/services/{id}/environments/{env}/jobs/{job}/logs?follow=&tail=` | | `LogLine[]` or SSE (ends with the job, then `end`) | reveal (a job's output can be the variables) |
| `POST /v1/apps/services/{id}/environments/{env}/jobs/{job}/cancel` | | `Job` | deploy* |
| `GET /v1/apps/services/{id}/environments/{env}/private-network` | | `PrivateNetwork` (404 none) | read |
| `PUT /v1/apps/services/{id}/environments/{env}/private-network` | `{ secret, routes, kind?, login_server? }` (a private network into the customer's own, Cloud Run's Direct VPC egress and Fly's WireGuard peering: `secret` is `roll://<this env>/…`, the WireGuard config in roll secrets, bound to whoever sets it and read as them at each use (400 another environment's, 403 one they may not reveal); the config must be one `[Interface]` with an `Address` and `[Peer]`s: `PostUp`/`PostDown`/`PreUp`/`PreDown`, `DNS`, `Table`, `FwMark` and a full tunnel (`AllowedIPs` `0.0.0.0/0` or `::/0`) are 400s, said without the config's text; `routes`: 1–20 `{ name, target }`, `name` a DNS name with a dot (`db.acme.corp`, never under `.internal`) that answers on the project network, `target` `host:port` in the customer's network (WireGuard: an address inside the config's `AllowedIPs`; Tailscale: a tailnet address or a `….ts.net` name, not port 1055; never loopback, link-local or broadcast), each port its own (400), each name one service's in the project environment (409); `kind` `wireguard` (the default) or `tailscale`: the secret is then a Tailscale auth key (one token), the node userspace and ephemeral with no capability, its routes through its SOCKS5 server (a target may be a MagicDNS name), and `login_server` a Headscale control server's http(s) URL (one line, nothing a command line could split). A closed environment's peer answers on its closed network and reaches its endpoint through a network of its own) | `PrivateNetwork` (its peer made now when something is deployed) | admin (it reaches into the customer's network, read as the setter) |
| `DELETE /v1/apps/services/{id}/environments/{env}/private-network` | | 204 (its peer and forwarders stop now) | admin |
| `POST /v1/apps/services/{id}/environments/{env}/data/copy` | `{ from_var \| from_secret_ref, into_existing?, link?, follow?, publication? }` (a Postgres database copied into the one the service is linked to, or with a `redis://`/`rediss://` source a Redis' keys into the linked roll Redis: `from_var` names a variable of the environment that holds the source's `postgres://` URL, `from_secret_ref` a `roll://` reference read once as the caller; never the URL itself. `link`: which linked Postgres database, with several. `pg_dump` piped into `psql` in a container of the official `postgres` image (pinned by digest) on the environment's network, in one transaction, signed in to the target as a role made for the copy; what it made ends up the database's owner role's (`roll_owner`), never a superuser's. The source's extensions are made first by the database's owner, not from the dump. A target with tables fails the job with exit code 64 unless `into_existing`, an extension the target can't have with 69. 400 for a source at a private address or a URL that isn't Postgres', a service with no Postgres link, a preview or a closed environment; 403 for a roll database of another project the caller may not read, or a reference they may not reveal; `follow`: the copy then follows the source (logical replication) until a cutover: a publication for all tables made on the source (`publication`: one of the source's own instead, which the source's role may not make), a slot made with its snapshot exported and the dump taken at it, then a subscription on the target (roll's own, applying as each table's owner, `copy_data = false`); refused, exit code 71, for a source whose `wal_level` isn't `logical` (each platform's fix said), one older than 10, a table with no primary key or replica identity (under a publication for all tables an `UPDATE` on it fails on the source), a missing `publication`, a role that can't make the publication or the slot, a target older than Postgres 18, or a published table the target has as a system table or as a role's other than the app's owners (the subscription dialing the source through a relay of its own: the target's compute has no route out); 400 too for `follow` in an environment with data of its own. 409 `not_deployed`, `paused`, `spend_limit`, and `limit_reached` while another copy runs there or one follows its source there. A Redis copy: `link` names one of the linked Redis databases; every key `DUMP`ed and `RESTORE`d with what's left of its time to live by a tool in a container of the official `python` image (pinned by digest) on the environment's network, not one transaction (a failure keeps the keys copied); a target with keys fails the job with exit code 64 unless `into_existing`, which keeps the target's keys and never replaces one; a key's `DUMP` over 256 MiB or more than 64 GiB from the source stops it with 71; the source's only parameter is `ssl_cert_reqs` (`none`, `required`); 400 for a service with no Redis link, and for `follow`) | 202 `Job` (`command` says what is copied, never a URL): its log is `…/jobs/{job}/logs`, each table's rows then the totals (a follow's last line says it follows; a Redis copy's keys so far every two seconds, then its totals); `…/jobs/{job}/cancel` cancels it. Into production's database, what changing production's code asks first (403 without a fresh session or `reveal` on production), and a `from_secret_ref` (trimmed, as the copy reads it) of a `pv-`, ephemeral or untrusted environment is a 400. That's production's copy, and any other environment's without data of its own on a service with a production: its target is the linked database itself, production's (the 403 says "this environment has no data of its own") | deploy* |
| `GET /v1/apps/services/{id}/environments/{env}/data/copy/{copy}` | | `CopyFollow`: a copy that follows its source (`{copy}` is its job), and how far behind it the target is now, as the target's subscription reads it (`lag`, null while it copies or ends). 404 for a copy that doesn't follow, or once it's cut over or canceled | read |
| `DELETE /v1/apps/services/{id}/environments/{env}/data/copy/{copy}?forget=` | | `{ id, ended, subscription?, source?, said?, forgotten? }`: the follow stopped: the target's subscription dropped (without the source, so it works with the source or the target gone), then the source's slot (its sender ended first) and the publication the copy made, from a container on the environment's network. `ended` false with each side's outcome when one couldn't be dropped: roll tries again every 10 minutes, and `said` on `GET` names the SQL to run on the source yourself. A copy still copying is canceled as its job is (`ended` false; its end drops what it made). `forget=1`: a follow whose subscription is dropped and whose source's slot can't be (its source gone for good) is forgotten without reaching the source (`forgotten`; `said` names what to drop there should it come back), so its service and environment can be deleted; 409 for any other. 409 during a cutover. Audited as `audit.data.copy_canceled` (`forgotten`) | deploy* |
| `POST /v1/apps/services/{id}/environments/{env}/data/copy/{copy}/cutover` | `{ timeout_s? }` (how long to wait for the target to catch up: 1–600, default 60) | `{ id, ok, steps: { step, ok, said }[] }`, the steps in order, stopping at the first that fails: `maintenance` (nothing of the environment's writes: a web service's maintenance on, its instances scaled to zero (paused) as a worker's or a cron's are, its schedules paused), `caught_up` (the source's position read, then waited for until the slot confirms it), `sequences` (each sequence the source used set to its `last_value` in the target), `source_quiet` (the source's next transaction id read again: a transaction started since `caught_up` means something still writes to it, and the cutover stops; its position is compared instead when one was running as `caught_up` began), `ended` (the subscription, slot and publication dropped), `redeployed` (the environment's own variable named the link's `DATABASE_URL`, the old database's, removed, then redeployed and followed until live), `serving` (what it stopped started again: schedules on, maintenance lifted, resumed). A failure before `ended` puts the environment back (`put_back`) and the copy follows again; after it, maintenance stays on (and the pause too, when another link can't be read by then). 409 unless the copy follows now, and, with nothing stopped, while a deploy would stop on a variable that can't be read. Audited as `audit.data.copy_cutover` (each step's outcome). On production's database (production's, or an environment's without data of its own on a service with a production), what changing production's code asks first | deploy |
| `GET /v1/apps/services/{id}/environments/{env}/sandboxes` | | `Sandbox[]`, oldest first | read |
| `POST /v1/apps/services/{id}/environments/{env}/sandboxes` | `{ image?, ttl_s?, cpu?, memory_mb?, variables?, network? }` (a short-lived container to run commands in, Vercel Sandbox's and Fly Machines': the live deployment's image, or `image` (a public one); up for `ttl_s` (60–86400, default 600) then removed by the owner's minute sweep; `cpu` 0.25–4 (0.5), `memory_mb` 256–8192 (512), metered as a console for as long as it ran; `variables` (false): the live deployment's variables and files, as a console has them, its links reached through them; `network`: `none` (default: a network of its own, the internet and nothing of the project) or `environment` (its private network); a closed environment's are always on its network (`none` asked is a 400). At most 10 per environment (409); 409 with nothing deployed, at the spend limit or paused) | 201 `Sandbox` | admin (it runs anything, with the variables when asked, as a shell; with `variables: true`, roll secrets' reveal rule there too, on any environment) |
| `GET /v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}` | | `Sandbox` | read |
| `DELETE /v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}` | | 204 (stopped and removed now) | admin |
| `POST /v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}/exec` | `{ command, timeout_s? }` (`sh -c <command>`, at most 64 KiB; killed after `timeout_s`, 1–600, default 60) | `{ exit_code: number \| null, timed_out, stdout, stderr, truncated }` (each stream's first 1 MiB as text, `truncated` when more was dropped; `exit_code` null when it was killed at its timeout). 409 once the sandbox ended. Audited without its text (`sandbox.command`, its length and exit code) | admin |
| `GET /v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}/files?path=` | | the file's bytes (`application/octet-stream`, at most 1 MiB; 404 none, 400 a directory or more) | admin (a file can be anything the sandbox holds) |
| `PUT /v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}/files?path=` | the file's bytes (at most 1 MiB) | `{ path, bytes }` (written at `path`, an absolute path without `..`, its directory made) | admin |
| `GET /v1/apps/services/{id}/environments/{env}/domains` | | `Domain[]` | read |
| `POST /v1/apps/services/{id}/environments/{env}/domains` | `{hostname}` | 201 `Domain` | deploy* |
| `POST /v1/apps/services/{id}/environments/{env}/domains/{host}/verify` | | `Domain` | read |
| `GET /v1/apps/services/{id}/environments/{env}/silences` | | `Silence[]` open now: `{ id, until /* ms */, alerts: string[] /* none: all */, reason, created_at, every?: { windows: { from: string; to: string }[]; timezone?: string } /* a repeating one: quiet only inside these */ }` | read |
| `POST /v1/apps/services/{id}/environments/{env}/silences` | `{ until?: number /* ms, in the next 30 days; a repeating one's in the next year, a year by default */, every?: { windows: { from: string /* "sat 02:00" */; to: string }[] /* 1–14, weekly */; timezone?: string /* IANA; default UTC */ } /* a repeating silence: quiet only inside its windows (a nightly backup's, a weekly maintenance's) */, reason: string /* 1–200 */, alerts?: ("check.down" \| "check.slow" \| "heartbeat.missed" \| "crash_loop" \| "alert.memory" \| "alert.cpu" \| "alert.metric" \| "alert.errors" \| "alert.latency" \| "alert.capacity" \| "alert.log" \| "alert.route" \| "alert.slo" \| "alert.anomaly" \| "alert.csp" \| "cron.failed" \| "deploy.failed")[] /* none: all */ }` | 201 `Silence`: until then those events reach no notification target (on-call included); they're still kept, and an `alert.resolved` always goes out; at most 20 open (409); `audit.silence` | deploy on production, else write |
| `DELETE /v1/apps/services/{id}/environments/{env}/silences/{sid}` | | 204: alerts go out again from now | write |
| `GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}/image` | | `application/x-tar`, streamed: the deployment's image as `docker save` writes it, for `docker load` (roll secrets' reveal rule there, as an instance's files; `image.exported` audited); 409 for one never built or pruned, 400 where the node's runtime can't hand it out (its registry holds it) | reveal |
| `POST /v1/apps/services/{id}/environments/{env}/domains/{host}/claim` | | `{ claimed: false, txt: { name, value } }` (the `_roll-challenge` TXT to add, beside any value there: a token of this environment's own, kept a week) or, once DNS has it, `{ claimed: true, domain: Domain }`: the domain moved here in one write, verified, its certificate asked again, and the holder's `domain.expired` (`reason: claimed`); 400 when no other environment's custom domain holds the name, 409 when it moved meanwhile or the service's or project's domain cap is reached | admin (the holder may be production) |
| `POST /v1/apps/services/{id}/environments/{env}/domains/{host}/configure` | `{ provider?: "cloudflare" \| "route53" \| "clouddns" \| "digitalocean" /* where the domain's DNS is; cloudflare when left out. Only the provider's own fields are taken */; cloudflare_token?: string /* cloudflare: a roll:// reference to a Cloudflare API token, Zone:DNS:Edit on the domain's zone; read as the caller (refused unless they may reveal it; a sensitive key too, since it goes only to Cloudflare's API), for this call only, never kept */; digitalocean_token?: string /* digitalocean: a roll:// reference to a DigitalOcean API token with the domain scope, read as Cloudflare's is, under its own use (apps.dnsdigitalocean), and sent only to DigitalOcean's API */; role_arn?: string /* route53: the role roll assumes (arn:aws:iam::<account>:role/<name>) with its issuer's token for this environment (sub roll-apps:<project>:<service>:<env>, aud roll-apps-dns, an audience no instance is given): no key, and the session isn't kept */; hosted_zone_id?: string /* route53: the domain's hosted zone (Z…) */; workload_identity_provider?: string /* clouddns: the workload identity pool's provider that trusts roll's issuer (projects/<number>/locations/global/workloadIdentityPools/<pool>/providers/<provider>), allows the audience roll-apps-dns and takes this environment's subject alone; the token is Route 53's (the same sub and aud), never one for the provider's own name */; project?: string /* clouddns: the Google Cloud project the zone is in */; managed_zone?: string /* clouddns: the zone's name */; service_account?: string /* clouddns: a service account to act as; left out, the environment's own principal in the pool (its subject's, never the pool) writes */; replace?: boolean /* delete the name's A and AAAA records (its old host) for the CNAME */ }` | `Domain`, checked: where `record` asks, its `_roll-challenge` TXT (beside the name's other values), then its CNAME (flattened at an apex at Cloudflare; a 400 at the others, which hold none there), written there first; 409 naming the name's A and AAAA records when it has some and `replace` isn't set (the TXT is written all the same) (400 with the provider's answer when it refuses; 400 at DigitalOcean, where a replace isn't one change, when the name holds anything but A, AAAA and CNAME records, before any is deleted, and one naming the values deleted when the CNAME then fails; 400 for a wildcard, whose records are added by hand; 400 for another provider's field; 403 when roll's issuer signs nothing for the environment, an untrusted preview's). Each call that reaches a provider is audited (`domain.configured`: the hostname, provider, `replace` and `result`, with the role or the pool's provider, never a token) | deploy on production, else write |
| `PATCH /v1/apps/services/{id}/environments/{env}/domains/{host}` | `{ redirect_to?: string \| null, port?: number \| null }` (a field left out stays) | `Domain` (`redirect_to`: another hostname of the environment that serves it: no loops or chains; null serves the app again. `port`: another of the app's ports this hostname goes to, Railway's target port, published from the next deploy (until then the host answers 502, never the main port); null: the service's own. A web service's custom domain only, not in a closed environment (409)) | deploy* (it changes what a hostname serves) |
| `DELETE /v1/apps/services/{id}/environments/{env}/domains/{host}` | | 204 | delete |

- Creating a service makes its `production` environment, places its card on the project's canvas
  (at `x`, `y`, or the first free spot when both are left out or 0), and, for a repo or an image,
  queues the first deploy at once (a Git URL too). An upload service waits for `roll up`. A Git
  source's deploy takes a `revision` only as a full commit id.
- In `PATCH` bodies (`build`, `run`) a field set to `null` goes back to its default; fields left
  out stay.
- `…/deploys/{dep}/logs?follow=1` ends when the deployment is done (at once for one that is).
- **What's open ends when its opener may not be there any more** (docs/permissions.md, "What's open
  asks again"), and says why in a sentence (`why` below):
  - `…/shell` (WebSocket): `why` as text, then a close (1008) with it as its reason;
  - `…/exec`: `{"error": why}`, also after the command began, never an `exit`; then the same close;
  - `…/tunnel`: only the close with its reason;
  - `…/shell/sessions/{sh}/screen`: `event: closed` with `why` as its data (empty when the shell itself
    ended);
  - a followed log: a last `LogLine` (`stream: "system"`, `why` as its text), then `event: end`. Where
    roll only couldn't check for ten minutes, there's no `end` (nor a screen's `closed`): ask again, and
    the answer says.
- `…/usage` counts whole UTC days (`day` is days since 1970-01-01), today included, days without
  use as zeros.

A `roll up` upload (`application/gzip`) may carry `X-Roll-Message` (percent-encoded UTF-8: the
checkout's last commit, by default) and `X-Roll-Revision` (its sha), shown on the deployment,
`X-Roll-Branch` (percent-encoded UTF-8, 1–255 bytes, else ignored) and `X-Roll-Dirty: 1` (its tree
had local changes): the deployment's `git`, and its instances' `ROLL_GIT_COMMIT`,
`ROLL_GIT_BRANCH` and `ROLL_GIT_DIRTY`, as a Git source's (a redeploy, promote or rollback of it
keeps them), and `X-Roll-No-Traffic: 1` (`roll up --no-traffic`): built and health-checked to `ready` at its
own URL, as `no_traffic` is, not put live.

A log's `q` (1–200 characters) returns the lines with every word in it, any case (`"a phrase"` as
it's written (any case), `-word` absent (`-1` and `--flag` are words), `OR` between alternatives: `checkout "order 7" -health`,
`timeout OR refused`; `"OR"` quoted is the word), from memory and then
the stored chunks newest first (back to `since`), at most `tail` (2000); it reads at most 64 MiB
of stored logs and says so with `X-Roll-Search-Truncated: 1`.

`POST …/deploys` takes an `Idempotency-Key` header (1–200 printable ASCII): a retry with the same
key in the same environment, within a day, answers the deployment the first call queued instead of
queuing another. The same key with another `revision` or `message` is a 409. Keys that start with
`landing:`, `git:`, `git-tag:`, `base:` or `secrets:` are roll's own deploys' and answered a 400,
here and on `…/redeploy`: put something of yours in front.

Statuses: 400 a bad body, name, env or query; 404 no such service, environment, deployment or
domain; 409 a name or hostname that's taken, a rollback to a deployment with no image, a redeploy of an environment with nothing deployed, a cancel
of a finished deployment, a second volume instance; 413 an upload over 512 MiB; 503 with
`Retry-After` while the service's owner moves, and for an upload the node has no room for.

An upload (`…/deploys` with an archive, `PUT …/files`) is read once its caller is known to be
allowed it, and stored while it arrives. Whether they still are is asked again when all of it is there
(401 or 403, and nothing is done; docs/permissions.md, "An upload asks again"). A node takes as many at once as an eighth of its memory
allows (256 MiB to 2 GiB; 12 MiB for each, and up to 36 MiB for one that arrives faster than it's stored, where there's room)
and one owner's projects half as many. One that finds no
room after a few seconds, or none on the node's disk, answers 503 with `Retry-After`: send it
again, a deploy with the same `Idempotency-Key`. An upload has a minute to arrive and a second
more for each 32 KiB: a slower one, or one that stops for 20 seconds, is a 400.

### A rollback with its data

`POST …/deploys/{dep}/rollback` or `POST …/rollback` with `data: true` (README, "The data rolled
back with the code") also rewinds the environment's linked roll Postgres and Redis to the restore
points of the first deployment after `dep` that recorded them. `dry_run: true` answers 200
`DataRollbackPlan` and changes nothing. Before anything changes: 400 for a preview environment or a
`dep` that never went live; 403 naming each database whose restore route the caller may not call
(`POST /v1/projects/{id}/branches/{branch}/restore`, `POST /v1/redis/databases/{id}/restore`:
`delete` on the database, as roll-access decides the caller's own request, never roll apps'
rights); 409 naming each database that can't be rewound (no restore point, unlinked, past its
product's history window, or used by another environment or service too, which it names), when the environment links none, when no later deployment recorded
restore points, when a deploy would stop on a variable that can't be read now, or while another of the environment's goes (`stale`). Then 202 `DataRollback`: it
goes on in the background on the service's owner (maintenance on, paused and its schedules off;
each rewind; the image's rollback; what it stopped started again), resumed there after a crash;
`GET …/data-rollback` follows it. Until it's `done` or `failed`, every other deploy of the
environment (any route, a push, a landing) is a 409, and so are `PUT …/environments/{env}` with
`paused: false` or `scheduled: true`.

## Shapes

```ts
type Overview = {
  services: Service[];
  runtime: "docker" | "fargate";
  /** The node that answered, on Docker (null on Fargate): README, "Isolation". */
  node: NodeStatus | null;
  /** Where generated URLs live: `up.roll.site`, `apps.localhost`. */
  domain: string;
  prices: Prices;
};

type NodeStatus = {
  /** `ROLL_APPS_DOCKER_RUNTIME` (`runsc`): customer containers' OCI runtime; null: the daemon's default. */
  oci_runtime: string | null;
  /** Whether a container on an instances' network gets data from 169.254.169.254, probed at start. */
  metadata_endpoint: "checking" | "blocked" | "reachable" | "unchecked";
};

type Prices = { cpu_second: number; gb_second: number; egress_gb: number; build_minute: number; stored_gb_month: number /* what roll stores: logs kept past the first week (an environment's 30 or 90 days) and build caches (shared by the services that build from one), metered hourly as stored_gb_hours */ };

/** A ceiling in US dollars at this node's `prices`: an instance's hour at its whole CPU and memory
 * (its sidecars' too; instances are metered on what they use, at most these). Nothing runs while it
 * sleeps; `min_instances` always do (a cron service's only during a run). Egress, builds and
 * stored logs are extra. */
type Quote = { instance_hour: number; idle_hour: number /* min_instances' */; scheduled_idle_hour: number | null /* the highest floor by the clock (run.schedule_scale), while it holds; null without one higher */; month: { least: number; most: number /* max_instances' all month */ }; scales_to_zero: boolean; currency: "USD"; note: string; prices: Prices };

type Source =
  | { kind: "repo"; repo: string /* owner/name in roll code (GitHub repos are mirrored there) */; root?: string }
  | { kind: "image"; image: string /* docker.io/library/nginx:1.27 */ }
  | { kind: "upload"; function?: true } /* `roll up`: each deploy carries its tree, kept only until its build ends. function: a function from the dashboard (README "Functions from the dashboard"): built by the "functions" builder (400 otherwise), each upload at most 20 UTF-8 files of 256 KiB with index.ts or index.js at its root (400 otherwise; never an image, uploaded or named in a deploy's `image`); with `run.type: "cron"` each run calls its handler once (`GET /`, `ROLL_FUNCTION_ONCE=1`) and ends, a 4xx or 5xx failing it */
  | { kind: "git"; url: string /* a public repository: https://, no credentials, a public address, not a repository on roll code here (use `repo`: 400 otherwise) */; root?: string } /* each deploy fetches its branch's head shallowly; a new commit deploys within five minutes */;

type Build = {
  /** auto: detect (a Dockerfile wins); dockerfile: use `dockerfile`; buildpacks: Cloud Native
   *  Buildpacks (the builder image's buildpacks detect and build it, README "Buildpacks"). */
  builder: "auto" | "dockerfile" | "functions" | "buildpacks"; // functions: a static site's netlify/functions and api/ as a Node service ("Functions in a static site")
  dockerfile?: string; // path in the tree, default "Dockerfile"
  /** builder "buildpacks": the builder image (default Heroku's heroku/builder:24, pinned by digest)
   *  and the image the app runs on (default: that builder's run image, pinned; with another
   *  builder, the builder image itself). Image references: name[:tag][@sha256:…], letters,
   *  digits and . _ - / : @, at most 255 (400 otherwise). */
  builder_image?: string;
  run_image?: string;
  install?: string;    // overrides the detected commands
  build?: string;
  start?: string;
  /** A repo or Git URL source deploys a push only when it changes a path these match
   *  (gitignore-style, from the repo's root, as CODEOWNERS; at most 50). roll.toml `[app] watch`
   *  wins over it. */
  watch?: string[];
  spa?: boolean;            // a single-page app (a page path with no file answers index.html); unset: detected
  output?: string;          // where a static build's files are, relative to the build's root (Netlify's publish directory): a Node app with one is built and that directory served as a static site; unset: detected (a generator's own, netlify.toml's publish, vercel.json's outputDirectory)
  target?: string;          // the tree's own Dockerfile's stage to build (--target): letters, digits, _ - . (64 at most)
  /** System packages the generated Dockerfile installs, apt (or apk on Alpine) in every stage built on an image:
   *  at most 50 names of lowercase letters, digits and + - . : = ~ _; refused for a static site and a
   *  distroless runtime, left to the tree's own Dockerfile. roll.toml `[app] packages` wins over it. */
  packages?: string[];
  /** The longest its build may take, seconds (Render's, Cloud Build's): 60–21600, held to the node's
   *  own limit (`ROLL_APPS_BUILD_TIMEOUT`, minutes, 30 by default; the build log says so when it
   *  is); unset: the node's. */
  timeout_s?: number;
  /** Its builder (Vercel's, Render's, Netlify's bigger build machines): "small" (2 vCPU, 4 GiB;
   *  the default), "medium" (4, 8 GiB) or "large" (8, 16 GiB): CodeBuild's compute type on the
   *  fleet, its build minutes metered ×1, ×2 or ×4; one node's Docker builds unsized (the build
   *  log says so) and meters ×1. */
  size?: "small" | "medium" | "large";
  /** Submodules fetched into the tree (default false: left out): each one .gitmodules names, at
   *  the commit its gitlink pins (relative URLs against the repository's, as git reads them),
   *  two levels deep and 32 at most. A Git URL service's come from their own public URLs; a roll
   *  code repo's from public URLs, public roll code repos (a relative URL, or roll code's Git
   *  address), and the private roll code repos `submodule_repos` names (any other fails the
   *  build: "<repo> isn't public; name it in build.submodule_repos"). */
  submodules?: boolean;
  /** The private roll code repos (`owner/name`, 32 at most) a roll code repo's submodules may
   *  come from. A token that sets it needs read on each (the catalogue lends it), so a writer to
   *  the service's repo can't build a repo it can't read by pinning it. */
  submodule_repos?: string[];
  /** The language's OpenTelemetry agent in a generated Dockerfile (default false): Node's
   *  (`@opentelemetry/auto-instrumentations-node`, by NODE_OPTIONS' --require) and Python's
   *  (`opentelemetry-distro`, bootstrapped, by PYTHONPATH's sitecustomize), the JVM's (Java,
   *  Scala, Clojure: OpenTelemetry's Java agent, by JAVA_TOOL_OPTIONS' -javaagent) and .NET 8 and
   *  later's (its automatic instrumentation: the CORECLR_* profiler variables, unless the app
   *  names a profiler of its own or sets CORECLR_ENABLE_PROFILING, and DOTNET_STARTUP_HOOKS), pinned and checksummed; started only
   *  while the environment's traces are on, joined to the app's own value; the plan's `otel`
   *  says which. None in the tree's own Dockerfile or another language (a note says so). */
  otel?: boolean;
  /** A Git URL service's Git LFS objects in place of their pointers (default false): from the
   *  repository's LFS batch API, checked against each pointer's sha256 and size, 2 GiB in all. */
  lfs?: boolean;
  /** Other builders' files (`railpack.json`, `nixpacks.toml`) name its install, build and start
   *  commands and its provider where nothing else does. Unset: they do for a service made since
   *  roll reads them; for one made before, the plan only says what each would change (a leftover
   *  file never changes its build at a push). false: never. Their apt packages, and `Aptfile`'s,
   *  are installed either way. */
  read_builder_files?: boolean;
};

type Run = {
  type: "web" | "worker" | "cron";
  port?: number;            // web: the port the app listens on (default from the plan; an image's own EXPOSE on a web service's first deploy, then the port its live deployment has; else 8080; PORT is set to it)
  start?: string;           // overrides the image's command
  teardown?: string;        // once before a preview (ephemeral) environment is deleted, in a container of its
                            // live image with its variables (at most 2 minutes, once per deployment; a failure is a
                            // job.failed event, never holding the delete)
  preview_seed?: string;    // once in a preview (`pv-`) environment after its first deploy goes live, as a job with its
                            // variables (a seed), once its template previews take connections (5 minutes at most).
                            // Read from the default branch's head (the service's settings, then roll.toml there),
                            // never the change's; never in production or a lasting environment, never twice for one
                            // environment as made (again after …/data/reset); a failure is said, never failing the
                            // deploy. A service with a `volume` skips it: a job doesn't mount the volume
  pre_deploy?: string;      // once per deploy, in a container of the new image with its variables and
                            // the project network (no volume), before the switch: a migration. A
                            // non-zero exit fails the deploy; the old one keeps serving
  release_after?: string;   // another service of the project (its name) this one goes live after: a push's deploy made
                            // for the same commit and environment as one of the leader's waits at `ready`
                            // (`release.state: "waiting"`) until the leader's has passed its pre-deploy and gone live,
                            // then switches; one whose leader fails, is canceled or replaced, or isn't live within
                            // `release_wait_s`, fails as `held_by_release`. A pre-deploy command the same as the
                            // leader's runs only there. No deploy of the leader for that push (a deploy of its own, a
                            // rollback): it goes live as now. 400: itself, a name the project hasn't, or a cycle
  release_wait_s?: number;  // how long such a deploy waits, 60–21600 (unset: 1800)
  schedule?: string;        // cron: five fields, in `timezone` (UTC when unset); 400 when no date matches it, as for schedules[]
  timezone?: string;        // cron: an IANA zone (Europe/Budapest), its daylight saving kept; 400 for an unknown one
  timeout_s?: number;       // cron: a run's limit (default 3600); web: a request's time to its answer's head, 1–3600, then a 504 (unset: 300, Cloud Run's default; upgrades and streams that began are the app's)
  retries?: number;         // cron: a failed or timed-out run is tried again this many times (0–5), after 30 s, then twice as long each time (10 min at most); each try its own run, `cron.failed` only for the last (a canceled run isn't tried again)
  min_instances: number;    // web: 0 scales to zero (default 0); worker: at least 1
  max_instances: number;    // default 3
  concurrency: number;      // requests in flight per instance before scaling out (default 50)
  cpu: number;              // vCPU per instance, 0.25–8 (default 0.5)
  memory_mb: number;        // 256–16384 (default 512)
  health_path?: string;     // web: GET it for a 2xx/3xx; none: the port accepting a connection.
                            // Also checked while running: health_failures in a row replace the instance
  health_timeout_s: number; // default 60
  health_every_s?: number;  // 2–300: between two checks while running; unset 10
  health_failures?: number; // 1–10: failed checks in a row that replace an instance; unset 3
  health_command?: string;  // worker: a shell command in each instance (`sh -c`, Docker's HEALTHCHECK), healthy on exit 0;
                            // unhealthy is replaced as a crash. Changing it is a deploy (it runs in production)
  suspend_after_s: number;  // default 30; 0 never suspends
  sleep_after_s: number;    // default 600; min_instances > 0 never sleeps below min
  volume?: { mount: string; size_gb: number; shared?: boolean /* every instance mounts it: the service scales past one and deploys overlap (concurrent writers are the app's to coordinate); off: one instance, the old stopped before the new starts */; backups?: { every_hours: number /* 0–168; 0: by hand only */; keep: number /* 1–90 */ } /* none: daily, seven kept */ };
  alerts: { memory_pct: number; error_pct: number; p95_ms: number; capacity_pct: number; log_match?: string /* the Logs search: words, "phrase", -word, OR */; log_count?: number; cpu_pct: number; metrics?: { name: string; above?: number; below?: number; minutes?: number; sum?: boolean }[]; routes?: { route: string /* a route group as `…/routes` names it ("/users/:id/orders"; a path is folded the same way), or a prefix "/api/*" */; method?: string; error_pct?: number /* 1–100, 0 off */; p95_ms?: number /* 0 off */ }[] /* at most 10, each with a threshold: one route's 5xx share or p95 over five minutes (20 requests at least), `alert.route` */ }; // default 90, 5, 0, 10 (0 off); cpu_pct: each instance's share of its cpu every minute of five, default 0 (off), `alert.cpu`; metrics (at most 10): one of the app's own gauges (each series' newest point, the largest, or their sum) above or below its one threshold in `minutes` (1–5, default 3) judgments running, `alert.metric`; capacity_pct: the share of five minutes' requests that found every instance busy at max_instances, `alert.capacity`: `alert.*` events over five minutes; log_match: text its stdout/stderr holds log_count times (default 10) in five minutes, `alert.log`
  /** A gradual rollout (README "Gradual rollouts"): increasing percents 1–99 (at most five; []
   *  switches at once, the default), each for step_s (1–3600, default 120); a step whose 5xx
   *  share reaches error_pct (1–100, default 5) of 20+ requests, and beats the old one's, rolls
   *  back; one that saw fewer than 20 by step_s goes on until it has (at most 3 × step_s, then
   *  it passes unjudged; one no request came to ends at step_s). Web services only; refused with a volume. manual: each step, once it passes, holds
   *  its split until a person says (`…/deploys/{dep}/rollout`), still judged while it waits. */
  rollout: { steps: number[]; step_s: number; error_pct: number; manual?: boolean; slo_burn?: number /* with run.slo: a step fails when the new deployment spends its budget this many times as fast as it lasts (1–1000, default 14.4) */; p95_pct?: number /* a step fails when the new deployment's p95 response time is more than this many percent above the old one's, with 20 requests on each side (1–1000, off unless set) */; overlap?: false /* the old instances stop (draining for drain_s) before the new ones start, so two never run at once (a bot, a scheduler); a web service's requests wait for the new one; no steps with it */; checks?: boolean /* the environment's browser checks run against the new deployment's own URL before it takes any requests (it starts at 0%); one that fails rolls it back */; untested?: false /* with no steps: a push nothing tested (no checks in its repo's roll.toml, no statuses on its commit) takes 10% of production's requests for step_s (30 s at most) first and is undone if it errors; false: it switches at once */ };
  /** The app speaks HTTP/2 without TLS (a gRPC server): the proxy and health checks use h2c,
   *  `te: trailers` passes, trailers come back. A WebSocket upgrade stays HTTP/1.1. Default false. */
  h2c?: boolean;
  /** With h2c (a web service): its health is gRPC's, a unary `grpc.health.v1.Health/Check` for
   *  this service ("" the whole server; at most 100 characters) that must answer SERVING, at
   *  start and every health_every_s, in place of health_path (Cloud Run's gRPC probes). */
  health_grpc?: string;
  /** A worker only: its instances follow `group`'s lag on `stream` (a roll stream on the
   *  service's project; another's is never read), or the depth of `queue` in `vhost` (a roll
   *  queues vhost on the service's project that the project stands for, `Workspace::trusts`;
   *  its ready and unacknowledged messages), or a queue's length in `redis` (a roll Redis on the
   *  service's project that the project stands for: a list's `LLEN`, `sidekiq`'s
   *  `queue:<name>`, `bullmq`'s `bull:<name>:wait`, `celery`'s list; with `due` also Sidekiq's
   *  `schedule` and `retry` jobs whose time has come; after 60 failed reads in a row, one
   *  instance), one per `per_instance` (default 1000), within min_instances–max_instances; read
   *  every 10 s on the owner, scaled in one at a time. Setting one needs read on that stream,
   *  queue or Redis (roll-access); a roll.toml can't set a Redis one. */
  scale?: { stream: string; group: string; per_instance?: number } | { vhost: string; queue: string /* ≤255 bytes each, no control characters */; per_instance?: number } | { redis: string /* ≤255 bytes */; list?: string; sidekiq?: string; bullmq?: string; celery?: string /* exactly one, ≤1024 bytes, no control characters */; due?: boolean /* sidekiq only */; per_instance?: number } | { metric: string /* a gauge of its own, by name */; sum?: boolean /* their sum; default the largest series */; per_instance?: number }; // a worker's: a stream group's lag, a queue's depth, or its own gauge (min_instances ≥ 1 for that: a stopped worker reports nothing)
  /** false: no public URL (its up.roll.site names, its deployments' and its custom domains are
   *  404s like an unknown address, at once); the private `<svc>.<env>.internal` still answers.
   *  Default true. Environment.url is null while it's false. */
  public?: boolean;
  /** A replaced or scaled-in instance's time to finish: its requests in flight, then SIGTERM,
   *  SIGKILL when it's up (Render's maxShutdownDelaySeconds). 1–300; unset (or null) 30. */
  drain_s?: number;
  /** A web service also scales on CPU (Render's target CPU): while its awake instances
   *  average over this percent of their CPU for a minute another starts (one at a time, up
   *  to max_instances), and fewer stay once they'd be under it. 10–100; unset, requests only.
   *  Only what the runtime measures counts (Docker's cgroup; not Fargate, which bills by size). */
  cpu_target?: number;
  busy_cpu?: number; /* 1–100: a web service's instance over this percent of its CPU counts as busy (Railway's sleep that watches activity): not suspended, put to sleep or scaled in until 30 s under it ("<instance> kept awake: CPU at N%" in the log); Docker only, as cpu_target */
  latency_target_ms?: number; /* 50–60,000: a web service also scaled on its answers' p95 (another instance while a window's p95 is over it) */
  oidc_audiences?: string[]; /* at most 5, 1–256 printable characters each: audiences its instances may ask roll's OIDC issuer for at ROLL_OIDC_URL (sealed; GET ?aud=, the first by default, also ROLL_OIDC_AUDIENCE) → {token, expires_at}: sub = roll-apps:<project>:<service>:<env>, an hour, the same token answered for a minute; 403 for another audience, an untrusted preview or a project that doesn't stand for the service; 503 with no issuer */
  /** And on memory (Render's target memory): the same, against the percent of each instance's
   *  `memory_mb` in use. 10–100; unset, not on memory. With both, whichever asks for more
   *  instances decides. Docker only, as cpu_target. */
  memory_target?: number;
  /** A worker that stops: started again `always` (default), on `on_failure` only (a nonzero
   *  exit or out of memory, up to restart_tries in a row, default 10, 1–100), or `never`; a
   *  clean exit under the last two isn't a crash. What it leaves stopped isn't replaced until a
   *  deploy or `…/restart`. 400 on another type. */
  restart?: "always" | "on_failure" | "never";
  restart_tries?: number;
  /** Replace each instance once it's this many hours old (Heroku's daily dyno cycling), so a
   *  slow leak never builds to a crash: 6–168, unset never. Each goes after its age plus a
   *  stable jitter of up to a tenth of it (by its name), one instance of an environment at a
   *  time, as `…/instances/{name}/restart` replaces one (a fresh one answering first where it
   *  can; a worker, a one-writer volume's or one with `rollout.overlap: false` stops first). Never while
   *  a deploy or a gradual rollout goes, in maintenance, frozen, paused or scaled to zero. Each
   *  is `audit.instance.restarted` with `scheduled: true` (actor `roll`). 400 outside 6–168 or on
   *  a cron service. */
  restart_every_h?: number;
  /** A web service keeps each visitor on one instance while it's up with room (Cloud Run's
   *  session affinity): a `roll_instance` cookie (a digest of the instance, never shown to the
   *  app), moved when another instance answers. 400 on another type. */
  affinity?: boolean;
  /** Its port speaks TCP, not HTTP (Railway's TCP proxy): each environment answers on a port
   *  of its own from the node's ROLL_APPS_TCP_PORTS (Environment.tcp), woken and spliced per
   *  connection, its allow list and maintenance applied; its HTTP names are 404s. A web
   *  service; no health_path, h2c, affinity or gradual rollout (its health is its port). */
  tcp?: boolean;
  /** Its port speaks UDP (Fly's UDP: a game server, DNS): each environment answers on a UDP port
   *  of its own from the node's ROLL_APPS_UDP_PORTS (Environment.udp), each client a flow whose
   *  first datagram wakes an instance, relayed both ways and ended after 60 s idle (1024 flows
   *  at most), its allow list, maintenance and rate limit (flows per client) applied. A web
   *  service, not a TCP one; no health_path, health_grpc, h2c, affinity, gradual rollout or
   *  sidecars (it's up once it runs); not in a closed environment. One node. */
  udp?: boolean;
  /** A deployment that enters a crash loop within ten minutes of going live is replaced by the
   *  one before it (a rollback: its image, no build, actor "crash loop"); a rollback's own
   *  deployment never is, so there are no two in a row. */
  rollback_on_crash?: boolean;
  /** A built service: build the same revision again, without the cache, when one of its base
   *  images moves in its registry (checked hourly on the owner). */
  rebuild_on_base?: boolean;
  queue_s?: number; /* 1–60: a web service's hard limit: at max_instances with every instance at its concurrency, a request waits this long for a slot, then a 429 (counted over capacity); unset, the least busy instance takes it past its concurrency */
  /** The language's continuous profiler (Cloud Profiler's, Pyroscope's; README, "Profiling"): a generated Dockerfile
   *  gets Node's (`@datadog/pprof` and roll's push loop, by NODE_OPTIONS' --require) or Python's (`pyroscope-io`, by
   *  PYTHONPATH's sitecustomize), pinned; the plan's `profiler` says which. Instances get a sealed `ROLL_PROFILE_URL`
   *  (whatever the source: an app may push pprof there itself) and push CPU and heap profiles each minute. */
  profiling?: boolean;
  skew_protection?: boolean; /* a web service: a request that names a deployment (x-deployment-id, ?dpl=, or the __roll_dpl cookie each page load gets), not a page load, goes to it when it's one of the last three live before the live one, which went live less than a day ago */
  /** A deploy whose image has a known vulnerability this severe or worse fails before it goes live: the scan runs
   *  before the rollout, and a scan that can't run or finish fails it too. Never a rollback's. Changing it is a deploy. */
  block_on?: "critical" | "high" | "medium" | "low";
  /** Where it runs: one of `GET /v1/apps/regions`' available ids (another is 400 `region_unavailable`); absent, the
   *  deployment's default. An environment may set its own (`EnvironmentPut.run.region`). */
  region?: string;
  /** Its service level objective: objective% of requests not 5xx (and, with latency_ms, of minutes with requests whose p95
   *  stays under it) over window_days (1–60, default 28). A burn 14.4× as fast as the budget lasts over an hour and its
   *  last five minutes, or 6× over six hours and their last half hour, is alert.slo; a web service's. Changing it is a write. */
  slo?: { objective: number /* 90–99.999 */; latency_ms?: number /* 1–60000 */; window_days?: number; routes?: { route: string /* as alerts.routes names one: "/api/checkout", "/users/:id", "/api/*" */; method?: string; objective: number /* 90–99.999 */; latency_ms?: number /* 1–60000 */ }[] /* at most 5: single routes' own objectives over the same window, judged on their own minutes (kept from the access log), each burning as `alert.slo` with data.route and data.method */ };
  /** Its own Prometheus endpoint (Fly's [metrics]): GET'd on each running instance every 15 s by the owner (never one
   *  asleep), at most 4 MiB and 2,000 series a scrape; counters, gauges, and histograms' and summaries' sum and count,
   *  each with an `instance` label, on …/app-metrics. port: the app's own by default (a worker's must say); not in a
   *  closed environment. Changing it is a write. */
  metrics?: { port?: number; path?: string /* default /metrics */ };
  /** Floors by the clock: in any of a rule's weekly windows (as a freeze's, in its timezone), its min_instances (up to
   *  max_instances) is the floor when higher; at most 10 rules. Changing it is a write. */
  schedule_scale?: { windows: { from: string; to: string }[]; timezone?: string; min_instances: number }[];
  /** Counts of its log lines: each minute, the lines of its output (stdout, stderr) matching pattern (any case, at most
   *  200 characters) as a gauge named name (a metric's name, unique), on …/app-metrics with source=log and for scale; at
   *  most 10. Changing it is a write. */
  log_metrics?: { name: string; pattern: string /* the Logs search, as alerts.log_match */ }[];
  /** Commands on a schedule on any service: each a job of the live deployment at its due times, skipped while its
   *  last job runs; at most 20; name a-z, 0-9 and - (unique, 32 at most), command 1–2000, timeout_s 1–86400. */
  schedules?: { name: string; schedule: string; command?: string; path?: string /* a web service's path GET'd instead of a command (Vercel's crons): through its own proxy on the owner, past its allow list, firewall, rate limit and access gate, with Authorization: Bearer $CRON_SECRET when the environment has one; a call still out skips the next; a non-2xx/3xx or no answer is cron.failed (data.path, http_status or error); timeout_s default 300 */; timezone?: string; timeout_s?: number; cpu?: number /* a command's run at its own size: 0.25–8 */; memory_mb?: number /* 256–16384 */; auth?: "oidc" /* a path's call: roll's OIDC token for the service (sub roll-apps:<project>:<service>:<env>, aud the environment's URL) as the bearer instead of CRON_SECRET; none issued is cron.failed */ }[];
  push?: { stream: string /* st_…, on the service's own project (the operator's) */; topic: string; group: string; path: string; environment?: string /* default production */; dead_letter?: string /* a topic of the same stream */; max_attempts?: number /* 1–100, default 5, with dead_letter */; timeout_s?: number /* 1–600, default 30 */; max_in_flight?: number /* 1–32, default 4: records POSTed at once, each from its own partitions */; auth?: "oidc" /* roll's OIDC token for the service (sub roll-apps:<project>:<service>:<env>, aud the environment's URL) as the bearer instead of CRON_SECRET; while none is issued nothing is POSTed */ }[]; /* a web service's, at most 4 (Cloud Run's Pub/Sub push), set here only (roll.toml refuses it), needing read on each stream and write with a dead_letter: each record POSTed to path through the environment's own proxy (past its gates, as schedules' calls are) as a CloudEvent in binary mode: its value the body, its content-type header the Content-Type (else application/octet-stream), ce-specversion 1.0, ce-id <topic>/<partition>/<offset>, ce-source /streams/<stream>/topics/<topic>, ce-type sh.roll.stream.record, ce-time, ce-partitionkey (its key, base64), ce-rollpartition, ce-rolloffset, ce-rollattempt, its other headers as ce-<name> (a-z, 0-9, at most 20, never one of those), Authorization: Bearer $CRON_SECRET when the environment has one; the group's offset committed on a 2xx, each partition in order, at least once; a failed POST tried again after 1 s doubling to 60 s, or after max_attempts to dead_letter with x-roll-error and x-roll-source headers */
  sidecars?: { name: string /* a-z, 0-9 and -, at most 20, unique */; image: string /* pinned to its digest with each deployment */; command?: string /* sh -c, instead of the image's own */; env?: { [name: string]: string } /* plain settings, at most 50, shown as they are: never a secret */; variables?: string[] /* the environment's own variables it gets, by name, at most 50 */; cpu?: number /* 0.1–2, default 0.25 */; memory_mb?: number /* 64–4096, default 128 */ }[]; // at most 4, a web service's or a worker's: containers in each instance's network namespace (localhost), started after it, frozen, stopped and removed with it, metered with it; Docker only (the fleet refuses them for now)
};

type Service = {
  id: string;
  project: string;          // workspace project id
  name: string;             // 1–32 of [a-z0-9-], unique in the project
  source: Source;
  build: Build;
  run: Run;
  template?: "mysql" | "mongodb" | "rabbitmq"; // made from a template (README, "MySQL", "MongoDB", "RabbitMQ"): it stays private (`run.public: true` is a 400), and a `service` link to it gives `DATABASE_URL` and `MYSQL_*` (MySQL), `MONGODB_URL` (`mongodb://…/dashboard?authSource=admin`) and `MONGODB_HOST`, `_PORT`, `_USER`, `_PASSWORD`, `_DATABASE`, or `AMQP_URL` (`amqp://…:5672/%2F`, the vhost percent-encoded) and `RABBITMQ_HOST`, `_PORT`, `_USER`, `_PASSWORD`, `_VHOST`
  registry: { server: string; username: string; kind?: "ecr"; region?: string } | null; // a private registry's login (never the password; an ECR login's username is its access key's id)
  git_login: { host: string; username: string; secret?: string } | null; // a private Git repository's login (never the password; `secret`: the project secret it's read from)
  github: { installation: number; repo: string } | null; // connected to roll's GitHub App (`PUT …/github`)
  links: { kind: LinkKind; ref: string }[]; // what it links (no variables): the canvas draws them
  created_at: number;
  environments: EnvironmentSummary[];
};

type EnvironmentSummary = {
  name: string;
  state: InstanceState;
  url: string | null;
  active: { id: string; revision: string | null; created_at: number } | null;
  latest: { id: string; status: DeployStatus } | null;
  plan?: { provider: string; framework: string | null }; // what its build found it's made with: what runs, else its newest deployment's (absent: not built yet, or an image)
  attention?: ("crash_loop" | "capped" | "paused" | "held" | "maintenance" | "deploy_failed")[]; // what wants its owner's eye (absent: nothing)
  needs_deploy: boolean;     // settings, variables, links or the project's secrets changed since the active deployment (cached a minute per environment)
  ephemeral: boolean;        // a preview environment
  region: string;            // where it runs: its own run.region, else its service's, else the deployment's default (GET /v1/apps/regions)
};

type FieldMatch = { name: string /* 1–128, no spaces */; contains?: string /* 1–256 */ };

type InstanceState = "none" | "stopped" | "suspended" | "waking" | "running" | "crashed" | "deploying";

type Patch<T> = { [K in keyof T]?: T[K] | null }; // null: back to the default
type NewService = { project: string; name: string; source: Source /* may be left out with a template: its image */; template?: "mysql" | "mongodb" | "rabbitmq" /* MySQL 8.4 (README, "MySQL"): the template's pinned image, run settings (a private TCP service on 3306, min and max one instance, a 10 GB volume at /var/lib/mysql backed up daily, seven kept) under the request's `run`, and generated variables MYSQL_ROOT_PASSWORD, MYSQL_DATABASE, MYSQL_USER and MYSQL_PASSWORD under the request's, all four sealed. MongoDB 8 (README, "MongoDB"): the same on 27017 with its volume at /data/db, and MONGO_INITDB_ROOT_USERNAME (root), MONGO_INITDB_ROOT_PASSWORD (32 random characters) and MONGO_INITDB_DATABASE (app), all three sealed. RabbitMQ 4 with its management plugin (README, "RabbitMQ"): the same on 5672 (15672, the management UI, private too) with its volume at /var/lib/rabbitmq, and RABBITMQ_DEFAULT_USER (app), RABBITMQ_DEFAULT_PASS (32 random characters), RABBITMQ_DEFAULT_VHOST (/) and RABBITMQ_NODENAME (rabbit@localhost), all four sealed. 400 for another name, a source that isn't an image, or `run.public: true` */; build?: Patch<Build>; run?: Patch<Run>; variables?: { [name: string]: string } /* production, before its first deploy */; sealed?: string[] /* which of those are sealed from the start (a template's generated secrets) */; registry?: { username: string; password: string; server?: string } /* an image's login, before its first pull (as PUT …/registry) */; git_login?: { username: string; password: string } /* a private Git repository's login, before its branch is checked (as PUT …/git-login) */; links?: { kind: LinkKind; ref: string; prefix?: string }[] /* at most 20, made before the first deploy (as PUT …/links); one that doesn't resolve makes no service */; branch?: string /* a repo or Git source: production follows it, its first deploy that branch's head (default: the repo's default branch); 400 when the repo has no such branch, or a Git URL doesn't answer */; functions_for?: string /* a site's id ("Run its functions"): this service runs its functions, and its edge functions' paths go here, kept by id (never to a service by its name). Only when made, never a PATCH: 400 unless it's a "functions" build in the site's project, 409 when the site has one already (one deleted, rebuilt or moved is replaced by the new one), and where the site has a production, what changing production's code asks (403 without reveal on production or a fresh session) */; x?: number; y?: number };
type ServicePatch = { name?: string; source?: Source; build?: Patch<Build>; run?: Patch<Run> };

type EnvironmentPut = {
  branch?: string | null;
  ephemeral?: boolean; // true on an existing environment of a template service that isn't ephemeral: the operator's only (403), and never a template's production (400); false on a template's preview left out at the deployment's cap (no passwords, no volume): 409, saying its preview's next deploy or a data reset gives it them first. A new lasting environment of a template gets its own passwords, sealed, as it's made; a deploy into any environment of a template without its root password is `inactive`, "skipped" with why
  /** Its name on the roll domain (`<hostname>.<domain>`): 3–56 of a-z, 0-9 and -, not starting or
   *  ending with -, never `--`, not roll's own (400); another environment's is 409, and so is any
   *  name while custom domains' CNAMEs point at the old one (no fixed `cname_target`). The old name
   *  stops answering at once (within a second on other nodes); the app's `ROLL_PUBLIC_URL` follows
   *  at its next deploy. */
  hostname?: string;
  /** Private (previews): visitors need `?roll_access=<token>` once (a host-only HttpOnly cookie
   *  `roll_access_<env>`, then a 302 to the URL without it), else a 401, before anything wakes.
   *  The token is 20–200 of [A-Za-z0-9_-]; only its SHA-256 is stored, and the app never sees
   *  the cookie. null: public again. */
  /** Private: visitors need `?roll_access=<token>` once (a host-only HttpOnly cookie
   *  `roll_access_<env>`, then a 302 to the URL without it), else a 401, before anything wakes.
   *  The token is 20–200 of [A-Za-z0-9_-]; only its SHA-256 is stored, and the app never sees
   *  the cookie. `signed_in: true` (with or without a token): people signed in to roll who can
   *  open the project get in. A page load with no session goes to
   *  `<web_url>/dashboard/apps/visit?service=&env=&to=`, which asks `POST …/visit` as them and
   *  sends them back to `/__roll/visit?ticket=&to=` on the same host, where the ticket (one use,
   *  a minute) becomes a host-only HttpOnly cookie `roll_visit_<env>` (12 hours; the app never
   *  sees it) and a 302 to `to`; anything else is a 401. 409 without the node's `web_url`.
   *  Changing access ends every session, and a session asks again every 5 minutes whether its
   *  person may still open the project (a disabled account is turned away). null: public again. */
  /** `bypass_sha256`: the SHA-256 (hex) of an automation's secret (CI's end-to-end tests): a
   *  request with `X-Roll-Preview-Bypass: <secret>` goes in with no cookie or redirect. */
  /** `key_sha256` and `untrusted`: roll previews' on its `pv-` environments (400 on any other; 403
   *  unless the operator sends them). `key_sha256`: the SHA-256 (hex) of the preview's key
   *  (`ROLL_PREVIEW_KEY`): a request with `X-Roll-Preview-Key: <key>` goes in with no cookie or
   *  redirect, compared in constant time, never returned. `untrusted: true`: code from outside the
   *  repo, whose pages register no service worker (`Service-Worker: script` is a 403). Left out,
   *  each keeps what it was; `key_sha256: null` removes the key. Anyone but the operator gets a 403
   *  for `access: null` while either is set. */
  /** `bypass_issuers`: roll previews' too, on its `pv-` environments (400 on any other; 403 unless
   *  the operator sends them): its project's `bypass_issuers`, each `subject` resolved for this
   *  preview. A request with `X-Roll-Preview-Oidc: <CI's OIDC token>` that one of them takes goes
   *  in as one with the bypass secret does (no cookie or redirect, the header never reaching the
   *  app; `POST /__roll/snapshot` takes it too), never on an `untrusted` preview. The token is
   *  checked by `roll-oidc` at every request: the signature against the issuer's keys (fetched
   *  only from an issuer a rule names, through rolld's guarded client, and cached), `iss`
   *  exactly, `aud`, `exp`, `nbf`, then `sub` against `subject` (`*` any run) and every claim
   *  rule. A shared issuer's subject names one tenant (roll-oidc's rule: `repo:*` for GitHub's is
   *  a 400). Without the node's fetcher no token opens anything. Left out, they keep what they
   *  were; `null` or `[]` removes them; listed back as `bypass_issuers`. */
  access?: { token?: string; signed_in?: boolean; password?: string /* 8–200: visitors type it on roll's page (only its hash kept; a session cookie for 7 days, ended by a new password, never by the same one put again; 10 tries a client every 10 minutes) */; sso?: { provider: "github" | "google" | "sso" /* sso: the roll SSO connection that answers for the visitor's email domain (Okta, Entra ID) */; allow: string[] /* 1–100: "@acme.com" (a domain's people), "ada@acme.com" (one person), "org:acme" (a GitHub organisation's members; github only), "group:engineering@acme.com" (a group in acme.com's provider's ID token, for acme.com's people; sso only); kept in lower case */ } /* people the provider vouches for, roll's or not (409 on a node without roll's accounts) */; callers?: string[] /* other services of the project, by name or id (`/env` for one environment), let in with roll's OIDC token for audience `roll-apps:<service id>/<env>` as `x-roll-caller`; alone, a gate only they pass; at most 20 */; bypass_sha256?: string; key_sha256?: string | null; untrusted?: boolean; bypass_issuers?: { issuer: string /* https://, the token's iss */; audience: string /* its aud */; subject: string /* its sub, or a pattern with * */; claims?: Record<string, string> /* roll-oidc's claim rules, at most 10 */ }[] | null /* at most 5, each issuer and subject once */; webhooks?: { path: string /* absolute, exact; no query, %, . or .. */; token_sha256: string }[] /* a preview (ephemeral) environment's only, at most 20 (roll previews' webhook URLs): a request to `path` with `?roll_hook=<token>` goes in, any method, no cookie, `roll_hook` taken out of the query the app sees; listed back as `webhook_paths` only */ } | null;
  /** Creating it: start with this environment's variables, except its sealed ones (ignored when it exists). */
  variables_from?: string;
  /** A push deploys only once its commit's checks pass (statuses other than roll apps' own):
   *  pending waits (up to an hour; `Environment.waiting_for_ci` names it), a failure skips it.
   *  A roll code repo's service, a Git URL service on roll's GitHub App (`PUT …/github`),
   *  whose checks are GitHub's check runs and commit statuses, or one on GitLab (gitlab.com, a
   *  `gitlab.…` host) or Bitbucket with a Git login, whose checks are its commit statuses (its
   *  pipelines' jobs) read with the login's token (roll's own left out; none at all is waited
   *  on for a minute, as they may not have started; roll's deploy statuses are posted there
   *  too); 400 otherwise: another Git
   *  host's service deploys from its workflow after its tests (sdk/apps-github-action) with
   *  the environment's branch unset. */
  wait_for_ci?: boolean;
  /** An image service whose image has a tag: deploy when the tag points at a new digest
   *  (checked every 5 minutes on the owner; actor `tag watch`). 400 otherwise. */
  /** Redeploy (the same image, the new values) when the project's secrets change, checked each minute
   *  on the owner against roll secrets' digest; off by default. */
  redeploy_on_secrets?: boolean;
  /** Its instances send OpenTelemetry traces and metrics to roll: `OTEL_EXPORTER_OTLP_ENDPOINT`
   *  (this environment's address, a token of its own in it), `OTEL_EXPORTER_OTLP_PROTOCOL`,
   *  `OTEL_TRACES_EXPORTER=otlp`, `OTEL_METRICS_EXPORTER=otlp`, `OTEL_LOGS_EXPORTER=none` (its own
   *  `otlp` sends logs too) and `OTEL_SERVICE_NAME` from the next deploy (its own variables win).
   *  409 where the node has no OTLP address. */
  traces?: boolean;
  /** What its code may reach (roll previews' `egress`): `roll` runs its instances, from the next
   *  deploy, on a network of the project environment's own with no route out (Docker
   *  `--internal`): roll is reached (its links' relays, the project's services there), nothing
   *  else. `hosts` (at most 20 names, `*.` for subdomains; never addresses) are still reached on
   *  443 and 80 through its egress proxy, by `HTTP_PROXY`/`HTTPS_PROXY` (with `NO_PROXY` naming
   *  roll's own; the app's own variables win), at public addresses only. 400 for hosts with
   *  `open`; 409 where the node's runtime can't close a network (Fargate). null: `open`. */
  egress?: { mode: "roll" | "open"; hosts?: string[] } | null;
  /** Web Vitals: from the next request its HTML page loads (200, uncompressed by asking the app
   *  for identity) get `<script src="/__roll/vitals.js" defer>` before `</body>` (the page's
   *  caching stays the app's; its ETag made weak), which measures LCP, INP, CLS, FCP and TTFB in
   *  the browser and sends one beacon to `POST /__roll/vitals` on the same host when the page is
   *  hidden (at most 2 KiB; its path kept as a route, bounded numbers; 600 a minute an
   *  environment, then 429). No cookie, no id; the edge's country is kept. Off: those paths are
   *  the app's. */
  vitals?: boolean;
  /** CSP reports (Report URI's, Cloudflare Page Shield's): from the next request every answer
   *  carries `Reporting-Endpoints: roll="/__roll/csp"`, and each Content-Security-Policy or
   *  Content-Security-Policy-Report-Only policy (the app's or its `headers`') naming neither a
   *  report-to nor a report-uri gets `report-uri /__roll/csp; report-to roll` (report-uri for
   *  browsers without the Reporting API and plain HTTP; one with it ignores report-uri). `POST
   *  /__roll/csp` on its own hosts takes `application/reports+json` and `application/csp-report`
   *  (at most 16 KiB, 413; 50 reports read a body; 300 a minute an environment, then 429): only
   *  the directive, the blocked URI's origin, the document's path and the disposition are kept,
   *  never a query or fragment. A directive first blocked is `alert.csp`. Off: the path is the
   *  app's. Default false. */
  csp_reports?: boolean;
  /** Strict-Transport-Security on its answers when roll serves HTTPS, unless the app or its
   *  `headers` send one (Vercel's, Netlify's): null the default (`max-age=63072000`, two years),
   *  false none, or its own (max_age at most 63072000, 0 tells browsers to forget it; preload
   *  needs include_subdomains and a year at least). */
  hsts?: { max_age: number; include_subdomains?: boolean; preload?: boolean } | false | null;
  log_retention_days?: 7 | 30 | 90 | null; // how long its logs are kept (null: 7); a preview's stay 7 (400)
  keep_days?: number | null; // 1–90: its built deployments stay to roll back to that many days past the newest ten (Vercel's retention); null: only those
  scheduled?: boolean; // false: its schedules don't run (a cron service's, run.schedules' commands and calls), skipped and not made up when turned back on; deploys and POST …/runs still go; default true (roll previews turns pv- environments' off)
  data?: "branch" | "none" | null; // admin: data of its own, a branch of each database it links (made now and at each deploy for links made since; an environment's services share one), its link variables the branch's, never the database's. Each branch is a copy of production's, masked and subset as the project's previews are (their mode for the resource and their masks, applied before anything connects; settings unread or a mask failing: no branch). A new environment other than production and previews gets it when this is left out (so a member's new environment, which can't name `data`, gets it too), unless its service links only kinds that can't be branched (a tasks tenant: it shares, `cannot_branch` says so, and that asks production's check); a branch that can't be made then is left out (said in its log, never production's) and never fails the create. Until each branch is made and masked the environment is protected for members; then it's a developer's (a node without roll previews makes a full, unmasked copy, which keeps it protected). "none" (or null) shares production's: the databases themselves, deleting the branches no other environment uses; on a new environment, or one with data of its own, of a service that links data, that asks production's check (reveal on production, a fresh session), as `ephemeral: false` on an ephemeral one with no data of its own does. 400 for "branch" on production and previews (roll previews branches theirs)
  closed_by?: string | null; // with egress, the operator's only (roll previews in process, or any caller on an open daemon; a token needs admin; 403 for a user's token or a signed-in person): who a closed environment's placeholders are made by (usr_… or token:…); null, no one (its keys bound to hosts withheld); unset, whoever set the egress
  untrusted?: boolean | null; // a pv- environment's only, the operator's only (roll previews in process; 403 for anyone else, 400 on another environment): whether its code is from outside the repo, whatever its access (the same flag as access.untrusted, which it sets too); kept apart from access, so access: null (a public preview) never clears it. A pv- environment never told counts as untrusted for seeding (a restore from another environment into a pv- environment, README, "Templates in previews"); false: the repo's own. true also deletes, before answering, the preview's environments seeded from another environment while it was trusted (409 while one's service is owned by another node: its pass deletes it within 10 s)
  badge?: boolean; // a deploy status badge at GET /_roll/badge/<service>/<env>.svg on the apps listener, answered to anyone (Netlify's): live, deploying, waiting, failed, paused or not deployed; false: 404
  approvals?: 0 | 1 | 2 | 3 | null; // admin (as freeze): people other than a deployment's author (the person behind it: their session, their own token, the operator) who approve it (`…/approve`) before it goes live; a waiting build doesn't run (no instance, its own URL 409) until then: deploys, redeploys, promotions and automation's build to ready and wait (a service that can't wait beside the live one: 409, or skipped), putting one live without them is a 409 unless an admin's `X-Roll-Override: 1` (audited `approvals.bypassed`); rolling back to what was live needs none; never a preview's (400)
  report?: boolean; // false: its deploys post no commit status and no GitHub Deployment (someone else reports them: roll previews, for its `pv-` environments)
  preview_host?: string | null; // the one DNS label it answers to under its project's preview domain (`<label>.preview.acme.dev`; roll previews sets it), unique in the project (409); null: none
  follow_tag?: boolean;
  deploy_tags?: string | null; // a Git URL service: deploy the repository's new tags matching this (`v*`: `*` any characters; 1–100 of A–Z a–z 0–9 . _ / - + *) from its hook, each once, where the repository says it points; the tags already there when it's set never deploy; null stops it (400 for another source)
  /** A preview environment (ephemeral) only, set by roll previews: a visitor who came in through
   *  its access link gets roll previews' feedback button on its pages (`/__roll/feedback.js`
   *  before `</body>`, served from the preview's host), sending notes to the preview in roll's
   *  dashboard. 400 on another environment. */
  feedback?: boolean;
  /** Maintenance: `true` or `{message?}` (text, at most 500 characters) and its public names
   *  answer roll's 503 page (Retry-After 30) with the message, waking nothing; a deployment's own
   *  URL still answers. `false` or null serves again. */
  maintenance?: boolean | { message?: string | null } | null;
  /** Paused (Render's Suspend): its instances stop, and nothing runs, wakes (a request gets roll's
   *  503 "Paused" page), deploys (409), is scheduled (a cron run is skipped, not made up) or takes
   *  a job (409) until `false`. A push to its branch is logged, not deployed. */
  paused?: boolean;
  /** `true`: a person holds its deploys (Netlify's locked deploys): pushes, CI waits, deploy hooks
   *  and tag moves build to `ready` (`no_traffic`; a web service without a volume) for them to
   *  put live with `POST …/deploys/{dep}/rollback`, which keeps the hold; a service that can't
   *  run beside the live one isn't deployed (a hook's is a 409). Deploying by hand works as
   *  ever and doesn't end it. `false`: deploys resume, from this hold or a rollback's. */
  held?: boolean;
  /** Attack mode by itself (Vercel's automatic mitigation, Cloudflare's "I'm under attack"): once a
   *  minute's requests through its public names reach `per_minute` (10–10000000), every request
   *  without this hour's challenge pass gets the challenge page for `minutes` (5–1440, default 60),
   *  `attack.mode` is said and audited, and it ends on its own. A rule that denies still denies;
   *  verified search engines pass. null: never by itself. */
  attack_mode?: { per_minute: number; minutes?: number } | null;
  /** Attack mode on by hand until then (unix ms, within the next 24 hours); null ends it now. */
  challenge_until?: number | null;
  /** Paths (`/api/*`, at most 20, `*` only at the end) whose CORS preflights (`OPTIONS` with
   *  `Access-Control-Request-Method`) reach the app past the environment's gate (Vercel's OPTIONS
   *  Allowlist), so a page on another of its sites can call it with its own credentials; the request
   *  the preflight clears still meets the gate. Kept when `access` changes; 409 for an environment
   *  without a gate; null: none. */
  preflight?: string[] | null;
  /** Its own HTML instead of roll's pages, each at most 64 KiB (400 past it or empty); null goes back
   *  to roll's, a field left out stays. */
  pages?: { error?: string | null; maintenance?: string | null };
  /** Only these networks get in through its public names (deployment URLs too): at most 100,
   *  each `"a.b.c.d/n"`, an IPv6 `/n`, an address, or `{cidr, description?}`; kept canonical.
   *  Checked first, on the address the fleet vouches for (no address: 403). null or [] lets
   *  anyone in. The private network is unaffected. */
  allow_ips?: (string | { cidr: string; description?: string | null })[] | null;
  /** Each client's requests a minute through its public names (deployment URLs too), a token
   *  bucket per address the fleet vouches for: `burst` at once (default per_minute), then the
   *  rate; more is a 429 with Retry-After, before anything wakes. 1–100000 each; null: none. */
  rate_limit?: { per_minute: number; burst?: number } | null;
  /** Firewall rules (Vercel's), at most 50, in order: the first whose given fields all match
   *  decides (`allow` lets it in, `deny` is a 403 naming nothing); none matching lets it in.
   *  `path` exact or a prefix ending in `*`, matched on the path as an app reads it (decoded,
   *  `//` and dot segments resolved); `methods` any of; `user_agent` contained, case aside;
   *  `ips` the address the fleet vouches for in any of them (at most 100, kept canonical);
   *  `header` (any case), `cookie` or `query` (as written) there, holding `contains` (case
   *  aside) when it says. Checked after allow_ips, before the rate limit and any wake; HTTP
   *  only. null: none. */
  firewall?: { action: "allow" | "deny" | "limit" | "challenge" | "log" /* log: counts what it matches (firewall_hits) and goes on to the next rule */; path?: string; methods?: string[]; user_agent?: string; ips?: string[]; header?: FieldMatch; cookie?: FieldMatch; query?: FieldMatch; per_minute?: number /* limit's: 1–100000 a client */; burst?: number /* limit's (default a minute's worth) */; key?: string /* limit's client: "ip" (default), "header:<name>" or "cookie:<name>" (its value, hashed; a request without it counts by address) */; bots?: ("ai" | "search" | "preview" | "tools" | "verified" | "spoofed")[] /* kinds of client from roll's managed lists, any matching: AI crawlers and assistants' fetchers, search engines, link previews, HTTP tools and headless browsers; verified: a crawler whose address its operator's DNS vouches for (reverse, then forward); spoofed: one claiming such a crawler's name from elsewhere (not ai or search then; so is a claim that can't be checked in time). A verified search engine passes a challenge */; attacks?: ("scanners" | "traversal" | "sqli" | "xss" | "rce")[] /* kinds of attack from roll's managed patterns, any matching: probes for left-out files (/.env, /.git/, /wp-login.php) and scanners' user agents, ../ in any encoding, SQL injection, script in the request, Log4Shell/Shellshock/shell in a parameter; read on the path and query (decoded twice) and the user agent, referer and cookies, never a body */ }[] | null;
  headers?: { path?: string; set: Record<string, string>; replace?: boolean }[] | null; // at most 20; the app's own header wins unless replace; no framing or x-roll-* names
  redirects?: string | null; // its own redirects on any service: _redirects lines, each 301 (default), 302, 303, 307 or 308 to a path or another site's URL, patterns and conditions as a static site's; up to 20,000 on exact paths (looked up, winning over patterns) and 2,000 others, 1 MiB; a line that isn't one is a 400 naming it; empty or null: none (README, "Routes to other services")
  routes?: { path: string; service: string }[] | null; // at most 20: a path (a prefix ends in *) another service of the project answers, by name (not this one; 400 for one the project hasn't), its environment of the same name, the path and query as they came; the first that takes a path decides; checked after this environment's gates, past the target's
  checks?: { name: string /* a-z, 0-9, -, unique, ≤32 */; path?: string /* an HTTP check's, required there */; tcp?: boolean /* a TCP service's checks (and only theirs): its port connected to through its own network, contains looked for in its banner; no path, status, method, headers, body, browser or from public */; every_s?: number /* 30–3600, default 60 */; timeout_s?: number /* 1–60, default 10 */; status?: number /* the one it expects; default any 2xx/3xx */; contains?: string /* ≤200, its answer holds it */; browser?: string /* a browser check: a Playwright script (≤16 KiB, the body of an async function given page, context and url; it fails by throwing) run in Chromium after the page loads at path; every_s 300–3600, timeout_s 1–120 (README, "Browser checks") */; budgets?: { lcp_ms?: number /* 1–120000 */; cls?: number /* 0–10 */; ttfb_ms?: number /* 1–120000 */; kb?: number /* every response's body, 1–1000000 */; requests?: number /* 1–10000 */ } /* a browser check's: its lab metrics past any fail it */; from?: "roll" | "public" /* public: over the internet as a visitor's request (its DNS, a custom domain's TLS, the edge, its gates); default roll: through its own proxy past its gates */; host?: string /* a public check's: one of its active custom domains (over HTTPS); none: its own URL */; method?: "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" /* default GET */; headers?: Record<string, string> /* at most 10; a value's ${NAME} is the environment's own variable as its live deployment has it, in a check from roll only (400 from public); not Host, Content-Length, connection headers or x-roll-* */; body?: string /* ≤4 KiB, with POST, PUT, PATCH or DELETE */; slow_ms?: number /* 50–60000, not a browser check's: two passes in a row slower than it are check.slow (degraded on a status page), the next that isn't alert.resolved; a TCP check's time is its connect (and banner) */; assert?: ({ json: string /* "$.a.b": dotted, an array's index as $.items.0.id, ≤10 segments, no wildcards */; equals: unknown /* any JSON */ } | { not_contains: string /* 1–200 */ } | { header: string; matches: string /* 1–200, a plain substring */ })[] /* an HTTP check's, 1–5, all must hold; one that doesn't fails the try, named */; fail_after?: number /* 1–5, default 2: failures in a row before check.down */; recover_after?: number /* 1–5, default 1: passes in a row before alert.resolved */ }[] | null; // uptime checks, at most 5: each GET'd through the environment's own proxy on its owner (past its gates, as a schedule's call); fail_after failures in a row are check.down, recover_after passes alert.resolved; a check wakes a scale-to-zero service; null: none
  pause_schedule?: { windows: { from: string /* "fri 19:00" */; to: string }[]; timezone?: string } | null; // paused by the clock: as a window starts the environment is paused (as PUT {paused: true}), as it ends it's resumed, only what the schedule paused; a person's pause or resume inside a window holds until it ends; null: none
  mirror?: { environment: string; percent: number /* 1–100 */ } | null; // traffic mirroring: a copy of that share of GET and HEAD requests to another environment of this service, past its gates
  config?: { [key: string]: unknown } | null; // runtime config: at most 200 keys (letters, digits, _ . -), 64 KiB; its instances read it at ROLL_CONFIG_URL without a deploy (the first config needs one deploy, to give them the address); null: none. On production a key set or changed asks what changing production's code asks (a fresh session, `reveal` on production as well; removing one doesn't)
  snippets?: { at: "head" | "body_end"; html: string /* 1 byte to 16 KiB */ }[] | null; // at most 5: its own HTML before </head> or </body> of every 200 HTML page the proxy answers (an analytics or chat tag); null or []: none, its answer dropped (30 s at most), in that environment's own access log and metrics; never an upgrade, roll's own scheduled call or a request another environment sent; null ends it
  freeze?: { until?: number /* unix ms */; windows?: { from: string /* "fri 17:00" */; to: string }[] /* weekly, at most 14 */; timezone?: string /* IANA, default UTC */; reason?: string /* ≤200 */ } | null; // a deploy freeze: on until lifted with neither until nor windows; while on, pushes, tags, hooks and the Git watch build to ready (a person's hold), a person's deploy, redeploy or promotion is a 409 unless its body says the header X-Roll-Override: 1, which is admin (audit.freeze.overridden), and a rollback is never frozen; null lifts it
  split?: { environment: string /* another environment of this service */; percent: number /* 1–99 */ } | null; // a split test (Netlify's): that share of visitors, by their roll_bucket cookie (the top buckets; a gradual rollout takes the bottom ones), served by the other environment past its gates; never roll's own scheduled calls or a deployment's URL; null ends it
  heartbeats?: { name: string /* a-z, 0-9, -, unique, ≤32 */; every_s: number /* 60–604800 */; grace_s?: number /* 0–86400, default 300 */ }[] | null; // at most 10: something outside roll pings `/__roll/heartbeat/<token>` (any method) on the environment's host at least every every_s; one kept by name keeps its token; a new one's URL is in this answer's heartbeat_urls, once (only its SHA-256 is kept); one not pinged within every_s and grace_s is heartbeat.missed, the next ping alert.resolved; null: none
  /** Its own size, scale and region over the service's (min_instances, max_instances, cpu, memory_mb,
   *  concurrency, suspend_after_s, sleep_after_s, region; any other field is a 400). Each replaces the
   *  service's, null goes back to it; checked with the service's settings as one run (a region
   *  not available is 400 `region_unavailable`). */
  run?: { [field: string]: number | string | null };
};

type Environment = EnvironmentSummary & {
  service: string;
  branch: string | null;     // deploys on every landing on this branch (repo sources)
  instances: Instance[];
  domains: Domain[];
  port: number | null;       // locally, the service's own port (ROLL_APPS_PORTS)
  private: boolean;          // its hostnames answer only visitors with its access token, or who signed in
  signed_in?: true;          // people signed in to roll who can open its project get in (access.signed_in)
  sso?: { provider: "github" | "google" | "sso"; allow: string[] }; // people GitHub, Google or their organisation's SSO connection vouches for, by domain, email, GitHub organisation or provider group, get in (access.sso)
  preflight?: string[];       // paths whose CORS preflights reach the app past its gate
  callers?: string[];         // other services of the project let in with roll's token (access.callers)
  bypass_issuers?: { issuer: string; audience: string; subject: string; claims?: Record<string, string> }[]; // a preview's: CI's issuers whose tokens open it (access.bypass_issuers)
  notices?: string[];         // what to act on: its own environment's roll:// references kept before makers were that the next deploy can't bind on its own, "VAR (roll://…): re-save this reference to keep it working…" (after the window, "…it's refused since <date>"); and what of its variables couldn't be read when a restarted server or a new owner loaded it, which it keeps running through: "<what and why>: what runs is kept, and nothing else starts until this can be read" (only a link's missing: "…what starts now goes without them, and the next deploy stops on them", also after roll moved a closed environment to its next interception CA without them)
  password?: true;           // visitors may type its password (access.password; never returned)
  next_run_at: number | null; // a cron service's next scheduled run, once deployed
  volume_used?: { bytes: number; at: number }; // how full its volume was when last measured (hourly, on its owner), when it has one
  checks?: Check[];         // its uptime checks (as the PUT's)
  check_states?: { name: string; up: boolean | null /* null: not tried yet; false once down */; failures: number; last_at: number | null; status: number | null; ms: number | null; error: string | null; down_since: number | null; slow: boolean /* two passes in a row over its slow_ms, until one isn't */; failure_at?: number /* a browser check's last failure kept: …/checks/{name}/screenshot and /trace */; metrics?: { lcp_ms: number; cls: number; ttfb_ms: number; kb: number; requests: number } /* a browser check's lab metrics from its last run */; over_budget?: string /* its last pass was over its budgets, and how: never down */; deployment?: string /* a preview's: the deployment this result is of (production's browser checks run once on each of its heads; another or none: not run for the live one yet) */ }[]; // on its owner
  preview_seed?: { status: "due" | "starting" | "running" | "succeeded" | "failed" | "skipped" | "cancelled" /* a data reset stopped it under way, then set it due again */; job?: string /* its job (`…/jobs/{job}`, log `job:<id>`) */; error?: string /* why it failed, was skipped (a service with a volume, or a linked database left out at the deployment's cap) or was cancelled */ }; // a preview's first-deploy command (`run.preview_seed`); absent: not a preview, or nothing to run
  left_out?: string;        // a template's preview (`pv-`) left out: why it runs nothing (no passwords, no volume, its deploys `inactive`, "skipped") and how it's tried again (README "Bounded per node"); absent: it runs, or isn't one
  restore_refused?: string; // a preview's environment (`pv-`) with a volume: why `…/volume/backups/{bid}/restore` into it is refused whatever the backup (its code may be from outside the repo, or it's a template's preview that runs nothing); absent: one may go
  heartbeats?: { name: string; every_s: number; grace_s: number; added_at: number }[]; // as the PUT's (never a token)
  heartbeat_states?: { name: string; last_ping_at: number | null; due_at: number /* before the grace */; missed: boolean }[];
  heartbeat_urls?: Record<string, string>; // only in the answer to the PUT that added them: each new heartbeat's ping URL, shown once (a credential: left out for a caller that may not reveal)
  split?: { environment: string; percent: number }; // its split test, as the PUT's
  freeze?: Freeze; frozen?: true;                    // its deploy freeze, as the PUT's, and whether it's on now
  mirror?: { environment: string; percent: number }; // its traffic mirroring, as the PUT's
  snippets?: { at: "head" | "body_end"; html: string }[]; // its snippets, as the PUT's
  config?: { [key: string]: unknown }; config_version?: number; // its runtime config and version
  config_rotated_at?: number; // when its config's token was last rotated: the address before it reads until a deploy made after it is live
  pause_schedule?: { windows: { from: string; to: string }[]; timezone?: string }; // as the PUT's
  schedules?: { name: string; next_run_at: number | null; last: { job: string; status: RunStatus; started_at: number } | null; last_call?: { at: number; status?: number; ms: number; error?: string } /* a path schedule's last call */ }[]; // run.schedules as they stand: next due (none paused, in a preview or undeployed) and the job each last started
  crash_loop: { crashes: number; last_at: number; last_error: string } | null; // 3+ crashes in 10 minutes
  credentials_ending?: { kind: LinkKind; ref: string; deployment: string | null /* null: an instance or template read it */; at: number /* ms: revoked then, whatever runs */ }[]; // link credentials its running deployments still hold that end within a day: one roll secrets rotated, whose 7-day grace is ending (a link's old shared one handed over to roll secrets has no deadline) (docs/apps/links-in-secrets.md); a redeploy picks up the new one (absent: none)
  last_cold_start?: { at: number; ms: number; runtime_ms: number /* the container up */; app_ms: number /* then the app until it answered */ }; // on the node serving it
  canary: { deployment: string; share: number; waiting?: true } | null; // a gradual rollout under way: the percent of requests the new deployment takes; waiting: a manual rollout's step passed and it waits for a person
  run: { [field: string]: number | string }; // its own run settings over the service's ({}: the service's)
  hook: boolean;              // it has a deploy hook
  follow_tag: boolean;        // an image service's tag is watched: a new digest behind it deploys
  deploy_tags?: string;       // a Git URL service's new tags matching this deploy here, from its hook
  redeploy_on_secrets: boolean; // the project's secrets changing redeploys it (same image, new values)
  traces: boolean; // its instances send OpenTelemetry traces to roll
  vitals: boolean; // its pages measure their Web Vitals for roll (`…/vitals`)
  csp_reports: boolean; // its answers send CSP reports to roll (`…/csp-reports`)
  hsts: { max_age: number; include_subdomains?: boolean; preload?: boolean } | null; // its Strict-Transport-Security over HTTPS (null: none sent)
  approvals?: number; // approvals a deployment needs before it goes live (absent: none)
  badge_url?: string; // its deploy status badge, when `badge` is on
  log_retention_days: number; // 7 (default), 30 or 90: its logs (output, access log, traces, metrics, events, Vitals, CSP reports) are kept that long, then deleted hourly by the owner; a preview's are 7
  keep_days?: number;         // days its built deployments stay to roll back to past the newest ten (PUT keep_days)
  report: boolean; // its deploys are reported to the Git host (default true)
  preview_host?: string; // its label under the project's preview domain
  region_from: "environment" | "service" | "default"; // which its region is
  databases_in: { kind: LinkKind; ref: string; region: string }[]; // where the databases it links are, for those whose product says (Postgres: its project's region; a product's "local" is this deployment's region)
  far_from_data: boolean; // one of them is in another region than it
  egress_ips: string[]; // the addresses its outbound connections leave from (GET /v1/apps/egress-ips' ips); [] when the node doesn't say
  egress_stable: boolean; // they stay until an apps.egress_ips.changed says otherwise
  egress_source: "node" | "proxy"; // proxy: a closed environment, whose code's connections leave through its egress proxy, from the same addresses
  egress: { mode: "roll" | "open"; hosts: string[] }; // what its code may reach (roll: roll and the hosts)
  egress_refused?: { host: string; private?: true }[]; // hosts its egress proxy refused lately, oldest first, at most 20: not listed, or (private) listed but resolving only to private addresses
  scheduled?: false; // its schedules don't run (absent: they do)
  data?: { mode: "branch"; branches: { kind: LinkKind; ref: string; branch?: string /* its id: a Postgres branch's, a Redis database's */; name?: string; masked: boolean /* known to be masked under the rules its resource is masked under now (README, "An environment's own data"); false: a copy of production's data in the clear, which keeps the environment protected for members */; masks_kept?: string[] /* columns its database hides more of than the previews' rules do: what it hides stayed hidden */ }[]; left_out: { kind: LinkKind; ref: string; why: string }[] /* links the project's previews leave out (`skip`, or a data mode the kind hasn't): no copy of them there, never production's */; failed: { kind: LinkKind; ref: string; error: string }[] /* links whose branch failed (a mask failing or refusing, the product away), in roll previews' words and never a credential: no copy of them there, never production's, until a deploy makes one (a deploy fails with that error until then) */ }; // data of its own: the branches made for it (never their credentials), made in the background for a new environment (an empty list until then); absent: its links reach the databases themselves
  shares_production_data?: true; // an environment other than production and previews with no data of its own, of a service that links data: its links reach production's databases, so what it runs (a migration too) writes production's data. One made before data of its own was the default keeps sharing until it's given its own (`data: "branch"`)
  cannot_branch?: string[]; // with shares_production_data, when none of what it links can have its own yet (`tasks`): those kinds, sorted; absent when `data: "branch"` would give it its own
  closed_by?: string | null; // a closed environment's placeholders' maker (usr_…, token:…, operator); null: no one (its keys bound to hosts withheld); absent when open or closed before it was kept
  intercepted?: { requests: number; swapped: number; refused?: string[] }; // a closed environment's interception on its owner (roll secrets' placeholders) since that node started: requests filtered, placeholders swapped, the latest refusals' reasons (at most 20; never a value or a placeholder)
  feedback: boolean;          // a preview's pages carry roll previews' feedback button
  maintenance: { message: string | null } | null; // in maintenance (null message: roll's words); null: serving
  paused?: true;              // paused (absent: not)
  attack_mode?: { per_minute: number; minutes: number }; // when attack mode goes on by itself
  challenge_until?: number;   // attack mode is on until then (unix ms): every request without a pass gets the challenge
  held?: true;                // a person holds its deploys (`PUT … {held: true}`): automation builds to ready, a person puts it live
  held_why?: string;          // deploys held because a link made this environment protected after its maker (a project's developer, who may not deploy it now) deployed it: "needs an admin to redeploy after a link made this environment protected"; its running instances are kept, and nothing of that deployment starts with the environment's variables until an admin redeploys (one deployed while the environment was protected already is never held; docs/members.md)
  held_after?: string;        // deploys held after this rollback: pushes, CI waits, deploy hooks (409) and tag moves aren't put live until a person deploys, redeploys or promotes, or PUTs held: false; a secrets redeploy (the live image again) still runs
  pages?: { error?: string; maintenance?: string }; // its own pages (absent: roll's): error for the 502/503/504 while it can't answer or wake, maintenance while in maintenance
  allow_ips: { cidr: string; description?: string }[]; // only these networks get in through its public names ([]: anyone)
  tcp: string | null; // a TCP service's address, host:port (null until it has its port)
  udp?: string; // a UDP service's address, host:port (absent until it has its port)
  rate_limit: { per_minute: number; burst: number | null } | null; // each client's requests a minute (null: no limit)
  firewall: { action: "allow" | "deny" | "limit" | "challenge" | "log"; path?: string; methods?: string[]; user_agent?: string; per_minute?: number; burst?: number }[]; // its rules, in order (the PUT's fields)
  firewall_hits?: number[]; // requests each rule matched in the last 24 hours, in their order (a log rule's too; on the node serving it, so a takeover starts them again); absent without rules
  headers?: { path?: string; set: Record<string, string>; replace?: boolean }[]; // headers its answers carry (names lower case)
  redirects?: string;       // its own redirects (as the PUT's)
  routes?: { path: string; service: string }[]; // paths another service of the project answers
  scaling: { backlog: number | null; wanted: number } | null; // a worker following its work: the backlog last read (every 10 s) and the instances it wants
  wait_for_ci: boolean;
  waiting_for_ci: string | null; // the push (sha) waiting for its checks
  build_closed?: true;      // egress roll: its builds get no secret values (a build has the default network)
  base_updated?: string[];  // base images the live deployment was built on that have moved since in their registries
  created_at: number;
};

type Instance = { id: string; deployment: string; state: InstanceState; started_at: number | null; in_flight: number };

type DeployStatus = "queued" | "building" | "deploying" | "active" | "inactive" | "failed" | "canceled" | "superseded" | "removed" | "ready"; // ready: a no_traffic deploy, built and health-checked, never live

/** no_traffic: build, pull and health-check it, then stop at `ready` without switching (a web
 *  service without a volume; 400 otherwise). It answers on its own URL; a rollback to it puts it
 *  live. Every built deployment of a web service without a volume has its own URL:
 *  `<id without dep_>--<environment's host>` (`abc123def456--web-prod.up.roll.site`), behind the
 *  environment's access token when it's private; one instance at most, gone a minute after its
 *  last request, metered with the environment. */
type DeployCommits = {
  since: { id: string; revision: string } | null; // the deployment it's measured against; null: nothing to compare
  commits: { sha: string; summary: string; author: string }[] | null;
  complete: boolean;         // `since` was reached (false: more than 50, or not in its history: a rollback, another branch)
};

type NewDeploy = { revision?: string /* a commit, or a branch or tag by name (deployed once: the environment keeps following its branch); a repo service's: a full or short sha or a branch */; image?: string; message?: string; no_traffic?: boolean; no_cache?: boolean /* build from scratch (400 with an image): no cached layer, base images pulled again, the service's cache mounts empty from then on; an upload says it with `X-Roll-No-Cache: 1` */; /* during a freeze, the header X-Roll-Override: 1 (admin; audited): a body `override` is a 400 */ closed?: boolean /* true: 409 unless the environment is built closed (egress `roll` on a node that closes it: its own network, no secret value); a node that predates the field answers 400, so the request fails closed (roll previews sends it for a fork's head) */; expect_vars?: string /* the settings' and variables' hash it must go live with, or it fails ("its settings or variables changed after roll checked them"): what roll's gate sets for a service's own deploy (docs/mcp.md, "A service's own deploy"), which also pins its revision and refuses (409 `stale`) when the live deployment moved; a client that sends it only narrows */ };

type Deployment = {
  id: string;
  service: string;
  environment: string;
  status: DeployStatus;
  trigger: "push" | "manual" | "rollback" | "upload" | "api" | "settings" | "promote"; // settings: a redeploy
  approved_by?: string[];   // who approved putting it live, where its environment asks for approvals (a single deployment's GET)
  git?: { branch?: string; dirty?: true }; // an upload from a Git checkout (`roll up`'s X-Roll-Branch, X-Roll-Dirty): its branch, and whether its tree had local changes (a single deployment's GET)
  url: string | null;        // its own URL (`<id>--<env slug>` under the apps domain, the environment's scheme, port and access rules; never a project's preview domain): null for a worker, a service with a volume, one not public over HTTP, one never built, removed, pruned or waiting for its approvals
  actor: string | null;     // who asked: "git:<name>" for a push (its commit's author, as the commit claims it), the calling token or connection ("operator" for the operator's token); null when roll did it on its own
  revision: string | null;   // git commit of a repo or Git URL source, or of the checkout `roll up` uploaded from
  message: string;
  image: string | null;      // the built or pinned image, by digest once known
  plan: Plan | null;         // what the build detected
  rollback_of: string | null;
  error_detail?: string;     // what the app or the build printed when it failed (the step, its last line): the owner's, never in a commit status, an event or a notification
  fix?: string;             // how to fix a failure roll knows (the setting and its command), read from the error
  pruned_at?: number;        // pruned (older than the environment keeps): history only, its image gone; a rollback to it is a 409
  vulnerabilities?: ScanSummary; // its image's last scan for known vulnerabilities, once one ran (a builder that scans: one node's Docker)
  steps?: { step: "build" | "release_wait" | "pre_deploy" | "rollout" | "live" | "failed"; at: number }[]; // when each began: on GET …/deploys/{dep} only
  release?: {                // a follower's wait for its leader's release (run.release_after): lists and a single GET
    leader: string;          // the leader's deployment of the same push
    leader_service: string;
    leader_name: string;
    state: "waiting" | "released" | "held_by_release" | "ended"; // waiting at `ready`; released (queued to go live with its
                             // build); held_by_release (failed: its error names the leader's deployment, and its
                             // deploy.failed event has `reason: "held_by_release"` and `leader`); ended (canceled, or
                             // something newer went live while it waited: `superseded`)
    until: number;           // when it stops waiting (unix ms)
  };
  build_steps?: { name: string /* "[2/4] RUN npm ci", "[internal] load build context", "exporting to image", "exporting to oci image format", "exporting cache to Amazon S3" */; ms?: number /* once it finished */; cached: boolean /* its cache answered */; failed?: true /* where the build failed */ }[]; // its build's steps from BuildKit's progress, in order: on GET …/deploys/{dep} only
  error: string | null;
  created_at: number;
  started_at: number | null;
  finished_at: number | null;
  /** Milliseconds from the deploy's start to its first healthy answer. */
  ready_ms: number | null;
  pinned_at?: number;         // pinned (…/pin): never pruned
  image_bytes?: number;       // its image's size, where the runtime says (a deploy's log adds a hint past 1 GB)
  restore_points?: RestorePoint[]; // where each linked roll Postgres and Redis was before its pre-deploy ran: on GET …/deploys/{dep} only
};
/** Where a linked database was before a deployment's pre-deploy ran (README, "The data rolled back with the code"). */
type RestorePoint = {
  kind: "postgres" | "redis";
  ref: string;                // the linked resource
  branch?: string;            // what's rewound: a Postgres branch's id (the main one, or an environment's own), a Redis branch's database
  at: number;                 // unix seconds: the time it goes back to
  lsn?: string;               // Postgres: the WAL position it goes back to exactly
  timeline?: number;
  error?: string;             // it wasn't read (the deploy went on): it can't be rewound to this deployment
};
/** What a rollback with its data would rewind (`dry_run`), checked as it would be before it begins. */
type DataRollbackPlan = {
  to: string;                 // the deployment rolled back to
  from: string | null;        // what's live
  points_of: string;          // the deployment whose restore points it goes back to: the first after `to` that recorded them
  databases: (RestorePoint & { unrewindable?: string /* why not */; allowed: boolean /* the caller may call its restore route */ })[];
  ready: boolean;             // every database can be rewound, and the caller may rewind each
};
/** A rollback with its data, as it goes (`GET …/data-rollback`). */
type DataRollback = {
  id: string;                 // drb_…
  service: string;
  environment: string;
  to: string;
  from: string | null;
  points_of: string;
  state: "maintenance" | "rewinding" | "deploying" | "done" | "failed";
  databases: (RestorePoint & { state: "pending" | "rewound" | "failed"; kept?: string /* what keeps what it held until then: a Postgres branch, a Redis archive */; backup?: string /* its name, kept before the restore was asked: a retry keeps that one */; error?: string })[];
  deployment: string | null;  // the image's rollback, once made
  keep_variables: boolean;
  actor: string | null;
  error: string | null;       // why it failed
  started_at: number;         // unix ms
  finished_at: number | null;
};
type SloIndicator = { total: number /* requests, or minutes with requests */; bad: number; sli: number | null /* percent that met it */; budget_left: number | null };
type SloReport = { slo: { objective: number; latency_ms?: number; window_days: number; routes?: object[] } | null; availability?: SloIndicator; latency?: SloIndicator | null; burning?: { indicator: "availability" | "latency"; burn_rate: number; window: "1h" | "6h" } | null; routes?: { route: string; method?: string; objective: number; latency_ms?: number; availability: SloIndicator; latency: SloIndicator | null; burning: { indicator: "availability" | "latency"; burn_rate: number; window: "1h" | "6h" } | null }[] /* each of slo.routes against the window */ };
type Severity = "critical" | "high" | "medium" | "low" | "unknown";
type PushState = { /* the rule's own fields, as in run.push */ stream: string; topic: string; group: string; path: string; environment?: string; dead_letter?: string; max_attempts?: number; timeout_s?: number; max_in_flight?: number; auth?: "oidc"; lag?: number; off?: string; delivered: number; dead_lettered: number; last_delivered_at?: number; failing_since?: number; last_error?: string };
type ProjectUsage = { month: string; total_usd: number; projected_usd: number | null /* this month only */; rows: { service: string | null; name: string | null; environment: string | null; previews?: true; deleted?: true; usd: number; cpu_seconds: number; gb_seconds: number; requests: number; egress_bytes: number; build_seconds: number }[] };
type Explanation = { summary: string /* one sentence */; cause: string; steps: string[] /* what to change, in order, at most 5 */; confidence: "high" | "medium" | "low"; model: string; at: number; lines_left_out: number /* older log lines it didn't see */ } /* the model's words: shown as text */
type ScanSummary = { sbom?: true /* its SBOM is kept */; critical: number; high: number; medium: number; low: number; unknown: number; fixable: number /* with a fixed version */; scanned_at: number; scanner: string /* "trivy 0.76.1" */; error?: string /* the scan didn't finish: the counts mean nothing */ };
type Vulnerability = { id: string /* CVE-…, GHSA-…, a distribution's */; severity: Severity; package: string; installed: string; fixed?: string; title?: string; target: string /* the OS's packages ("debian 12.15") or a lockfile's path */ };


/** A project in one file: a root roll.toml's `[apps]` and `[databases]`, or a Compose file as them. */
type ProjectImport = {
  roll_toml: string;          // the file as roll.toml (a Compose file's, to keep)
  notes: string[];            // what a Compose file's import left out, and why
  apps: { [name: string]: {
    source: { kind: "repo"; repo: string; root: string | null } | { kind: "git"; url: string; root: string | null } | { kind: "image"; image: string } | { kind: "upload"; root: string };
    template: "mysql" | "mongodb" | "rabbitmq" | null; // `[apps.<name>] template`: made with it (`NewService.template`); its `source` is the template's image
    branch: string | null;    // a repo's production branch
    run: Patch<Run>;          // the run settings the entry names
    build: Partial<Build>;    // its [apps.<name>.build]: builder, builder_image, run_image, dockerfile, target (a stage), install, build, start, output (a Compose build's dockerfile and target too; an import's builder = "buildpacks" where the source chose buildpacks)
    links: { kind: "postgres" | "redis" | "bucket" | "stream" | "nosql" | "service"; name: string }[]; // databases below by name, or another app of the file (`service`)
    environments: { [env: string]: { branch: string | null; run: object /* an environment's own run settings */; variables: { [name: string]: string } /* set when it's made */ } }; // besides production
    variables: { [name: string]: string }; // set when the service is made, never over what it has
    generate: string[];       // `{ generate = "secret" }`: 32 random bytes in hex, made by whoever makes the service, once
    ask: { name: string; ask: string; default: string | null }[]; // `{ ask = "…" }`: asked of whoever makes it
  } };
  databases: { [name: string]: { kind: "postgres" | "redis" | "bucket" | "stream" | "nosql" } };
};

type PlanRequest = { repo: string; revision?: string; root?: string } | { git: string /* a Git URL, fetched at its branch's head as its deploy would be */; branch?: string; root?: string; git_login?: { username: string; password: string } /* a private repository's */ } | { files: Record<string, string> };

type Plan = {
  provider: "dockerfile" | "deno" | "node" | "python" | "go" | "rust" | "ruby" | "php" | "java" | "dotnet" | "elixir" | "scala" | "clojure" | "gleam" | "swift" | "dart" | "shell" | "static" | "functions" | "buildpacks";
  framework: string | null;  // next, django, rails, spring…
  language_version: string | null;
  install: string | null;
  build: string | null;
  start: string | null;
  port: number;
  dockerfile: string;        // what builds the image (the tree's own, or generated)
  notes: string[];           // why: "found pnpm-lock.yaml", "next build → .next"
  spa?: boolean;             // a static site with a client-side router
  /** Datastores the root's manifests have client libraries for ("pg in package.json"): New
   *  service offers to make and link them. Absent when none. */
  uses?: ("postgres" | "redis")[];
  variables?: string[]; // the names its `.env.example` (or `.env.sample`, `.env.template`, `.env.dist`, `example.env`) declares, at most 100, never their values: New service asks for them, and a deploy's log names those the environment doesn't set
  functions?: string[]; // a static site's function directories the functions builder runs (netlify/functions, api; "edge" with edge functions)
  edge?: { name: string; kind: "netlify" | "vercel"; file: string; paths: string[]; excluded?: string[] }[]; // its edge functions, run before its files on their paths by the functions service it made (NewService.functions_for), on Deno
  /** The Procfile's `release:` (Heroku's release phase): the deployment's pre-deploy command when
   *  the service sets none. Absent without one, and for a tree's own Dockerfile. A Procfile's `web:`
   *  (`worker:` for a worker) is `start` when the service names none. */
  release?: string;
  /** What its framework suggests a new service sets, offered by New service, never applied on
   *  its own: `pre_deploy` its migrations (Rails' db:prepare with db/migrate, Django's migrate,
   *  Laravel's migrate --force with database/migrations, Prisma's migrate deploy with
   *  prisma/migrations; none beside a Procfile's release), `health_path` the health route its
   *  routes declare (Rails' and Laravel's /up). */
  suggest?: { pre_deploy?: string; health_path?: string };
  /** roll's Next.js adapter is in the image (a Next 16 server, not its own Dockerfile): its
   *  instances share ISR, fetch and "use cache" entries (README, "Next.js across instances"). */
  next_cache?: boolean;
  /** Its Node build writes source maps (`--sourcemap`, or tsc with `sourceMap`): it starts with
   *  `--enable-source-maps` joined into NODE_OPTIONS (README, "Errors"). */
  source_maps?: boolean;
  /** The profiler the build added (`run.profiling`): `node` or `python`. */
  profiler?: "node" | "python";
};

/** Wired on a node today: postgres (DATABASE_URL and its parts: PGHOST, PGPORT, PGUSER, PGPASSWORD, PGDATABASE, PGOPTIONS, PGSSLMODE), redis (REDIS_URL, REDIS_REST_URL/TOKEN) and search. */
type LinkKind = "postgres" | "redis" | "bucket" | "stream" | "queue" | "nosql" | "search" | "service" | "tasks" | "sqlite" | "mysql";
type Link = { kind: LinkKind; ref: string; prefix: string; vars: string[]; indices?: string[] /* a search link's key's indices */; access?: "read" | "append"; rotates?: true /* a credential of its own, which POST …/rotate replaces (in roll secrets, per environment, once its keys are in the folder) */; revoking?: number /* its earlier credentials (a rotation's) still waiting to be revoked */ };
// `search`: `ref` is a roll search cluster (id or name). The link makes a data-only credential of
// its own, once (never the cluster's password): ELASTICSEARCH_URL and ELASTICSEARCH_API_KEY, or on
// an OpenSearch-flavor cluster OPENSEARCH_URL, OPENSEARCH_USERNAME and OPENSEARCH_PASSWORD (an
// internal user of its own). Kept
// sealed with the link; unlinking (or deleting the service) revokes it. A scoped token needs
// `reveal` on the cluster.
// `service`: `ref` is another web service of the project (its id); `URL` is
// `http://<name>.<env>.internal:<port>` in the linking environment, `PUBLIC_URL` its public URL
// when it has one there. The prefix defaults to its name (`API_`). A service's links go with it.
// `tasks`: `ref` is a roll tasks tenant (`default` for rolld's own). The link makes an API key of its
// own, once (`ROLL_TASKS_TOKEN`, kept sealed; unlinking deletes it), and each deploy reads
// `ROLL_TASKS_URL` (the tenant's API base, `/v1/tasks` under it) and the tenant's Standard Webhooks
// signing keys, read as the tenant with the link's own key (`ROLL_TASKS_SIGNING_KEY`, and `ROLL_TASKS_NEXT_SIGNING_KEY` for a rotation), the
// names roll previews' tenant branch sets. A scoped token needs `reveal` on roll tasks.

type Variables = {
  vars: { name: string; masked: string /* "" for an empty value, otherwise "••••••••" whatever its length */; source: "service" | "secret" | "link" | "roll" | "reference"; reference?: string /* a reference variable's template, `${{ api.KEY }}` */; sealed?: true /* never shown again: masked "••••••••" whatever its length */; file?: string /* kept as a file at this path in its instances */; runtime_only?: true /* only its instances get it, never a build's steps */; path?: string /* a value from roll secrets: the folder it comes from, "/" (the environment's) or "/services/<service id>" (the service's own, which wins) */ }[];
  /* Where the environment's variables live: roll apps' own until they move ("requested": a change request is open), then the service's folder ("moved": read from there, roll apps' copies kept until a deploy resolves from it; "folder": done). `available`: roll secrets holds the environment for the service, so they can move. */
  store: { folder: string /* "/services/<service id>" */; state: "apps" | "requested" | "moved" | "folder"; available: boolean; request: string | null };
  request?: string /* a PATCH's: the change request roll secrets opened for what went to the folder */;
};
type VariablesMove = { state: "apps" | "requested" | "moved" | "folder" | "declined"; folder: string; moved?: string[] /* names */; links?: string[] /* links' keys written as roll secrets' own links in the folder (docs/apps/links-in-secrets.md) */; links_refused?: string /* why roll secrets refused the links' keys: they stay roll apps', and the variables moved without them */; kept?: { name: string; why: string }[]; seq?: number /* roll secrets' change */; request?: string; refused?: string /* a deploy's: why roll secrets refused, the variables untouched */; message?: string };
// A value set with `${{ VAR }}` / `${{ service.VAR }}` is a reference, filled in at each deploy;
// setting one that names another service needs `reveal` on it (403), and one naming no service of
// the project is a 400.

type LogLine = { t: number; stream: "stdout" | "stderr" | "build" | "system"; instance: string | null; deployment: string | null; text: string; level?: "trace" | "debug" | "info" | "warn" | "error" | "fatal" /* what the app's own line says (JSON's level/severity/lvl/log.level, a name or pino's number; logfmt's level=; an upper-case level word among its first three); absent when it says none */; trace?: "start" | "more" /* part of a stack trace (the errors' joining, as the line is written): start on its first line, more on the rest from the same instance and stream; absent otherwise */ };

type RouteStat = { method: string; route: string; requests: number; errors: number /* 5xx */; client_errors: number /* 4xx */; p50_ms: number; p95_ms: number; max_ms: number };
/** A page view: a browser's page load (`Sec-Fetch-Dest: document`, else `Accept: text/html`) answered 2xx or 304. A visitor: an address and user agent on one day, counted for this answer only (never kept). */
/** A trace's root span, its duration and its spans' count. */
type TraceSummary = { trace: string; name: string; service: string; start_ms: number; ms: number; spans: number; error: boolean };
/** A span (OTLP's, as kept): ids in hex, times in Unix nanoseconds, its string/number/bool attributes. */
type Span = { trace: string; span: string; parent?: string; name: string; service?: string; start: number; end: number; error?: boolean; attrs?: [string, string][] };
/** A merged profile: its unit (`nanoseconds` of CPU over the profiles merged, or `bytes` in use in their average
 *  snapshot: one instance's heap, not the snapshots added up), how many profiles it merged, the deployments the
 *  window has whichever one was asked for (each one's count, for choosing one; the newest 100), and the merge as a
 *  tree from `root` (each frame's own value and its subtree's, callees largest first; at most 1,000 frames named, the
 *  rest of each frame's callees one `other`). */
type Profiles = { type: "cpu" | "heap"; unit: "nanoseconds" | "bytes"; minutes: number; deployment: string | null; profiles: number;
  deployments: { deployment: string; profiles: number }[]; cut: boolean; flamegraph: Frame };
type Frame = { name: string; self: number; total: number; children: Frame[] };
type Analytics = { minutes: number; step: number /* minutes a point of series stands for */; page_views: number; visitors: number;
  pages: { path: string; views: number; visitors: number }[]; referrers: { host: string /* the referring site's, never this one's */; views: number }[];
  countries: { country: string /* the edge's CF-IPCountry */; views: number }[];
  campaigns: { source: string; medium: string; campaign: string /* a page view's utm_source, utm_medium, utm_campaign, lowercased, "" where not given */; views: number; visitors: number }[];
  devices: { browsers: { browser: string; views: number }[]; os: { os: string; views: number }[]; classes: { class: "mobile" | "tablet" | "desktop" | "bot"; views: number }[] } /* from the user agent */;
  events: { name: string; count: number; props: { [name: string]: { value: string; count: number }[] /* its 5 most common */ } }[] /* POST /__roll/event {name, props?, path?} on the environment's host (or /__roll/track.js's roll.track), the 20 most counted */;
  series: { t: number; views: number; visitors: number }[]; cut: boolean /* only the newest 200,000 requests (and events) read */ };
type RouteStats = { minutes: number; requests: number; cut: boolean /* only the newest 50,000 requests read */; routes: RouteStat[] };

type Metrics = {
  step: number;              // minutes a point stands for: 1 up to a week (minutes=10080), 60 past it (up to 90 days: hourly rollups, counts summed, the rest their peak)
  minutes: number[];         // unix minute of each point, oldest first
  requests: number[]; errors: number[]; // 5xx
  p50_ms: number[]; p95_ms: number[]; p99_ms: number[];
  cpu: (number | null)[];    // cores used, average over the minute; null, as memory_bytes: instances ran and nothing could measure them (Fargate): they're metered by their size
  memory_bytes: (number | null)[]; // resident, max over the minute
  instances: number[];
  cold_starts: number[];
  cold_start_ms: number[];   // average of the minute's cold starts (0 when none)
  egress_bytes: number[];    // bytes answered (what egress is billed by); format=prometheus: roll_apps_egress_bytes_per_minute
  over_capacity: number[];   // requests that found every instance busy at max_instances (saturation); roll_apps_over_capacity_per_minute
  by_instance: {             // each instance it has now, its own last hour whatever `minutes` asks (on its owner, in memory)
    instance: string; deployment: string;
    minutes: number[]; cpu: number[] /* cores, average over the minute */; memory_bytes: number[] /* the minute's peak */;
  }[];
  volume?: {                 // a service with a volume: its size by the hour (measured hourly on its owner, 90 days kept)
    size_gb: number; points: { hour: number /* hours since 1970 */; bytes: number }[];
    full_in_days: number | null /* at its last week's pace (a least-squares line; a day of points at least), null while it isn't growing */;
  };
};

type Usage = {
  days: { day: number; cpu_seconds: number; gb_seconds: number; requests: number; egress_bytes: number; build_seconds: number; usd: number }[];
  total_usd: number;
};

/** In the event log, each written in the same transaction as the change it records. Sequence
 *  numbers commit in order with no gaps, so a reader moving past `next` never misses one. Kept 7 days. */
/* What an audit entry says a setting did (`data.changes` of `audit.settings`, `audit.environment`, `audit.limits`, `audit.drain.changed`, `audit.notification.changed`): each key the request set (one level down: `run.min_instances`), its value before and after as the resource's GET shows it, a key whose value didn't move left out. Only `key` for anything that can hold a secret (an environment's `access`, `config`, `data`, `checks`, `heartbeats`, `headers`, `snippets`, `preflight`, `closed_by`; a drain's `url`, `headers`, `bucket`, `search`; a target's `url`, `routing_key`, `api_key`), for a key neither side shows, and for a value over 1 KiB as JSON. Variables are never here: `audit.variables` names them (`set`, `unset`). `data.changed` still lists every key set. */
type AuditChange = { key: string; before?: unknown; after?: unknown };
type Event = { seq: number; at: number; kind: "deploy.active" | "deploy.failed" | "deploy.base_updated" /* data.image, was, now: a base image the live deployment was built on moved in its registry, once per new digest */ | "rollout.waiting" /* data.share: a manual rollout's step passed and it waits for a person (notified by default) */ | "deploy.ready" /* data.revision, url: built and healthy beside the live one (no_traffic, or a hold), waiting for a person to put it live (notified by default) */ | "crash_loop" | "spend.alert" | "spend.spike" | "spend.limit" | "alert.memory" | "alert.cpu" /* data.value, threshold, cpu: its instances' share of their cpu for five minutes (notified by default) */ | "alert.metric" /* data.metric, value, above or below, minutes: one of its own gauges past its threshold that many minutes running (notified by default) */ | "alert.errors" | "alert.latency" | "alert.capacity" /* data.value, threshold, requests, max_instances, concurrency: that share of five minutes' requests found every instance busy at max_instances (notified by default) */ | "visit.admitted" /* data.who, how: someone signed in to a gated environment (not notified by default) */ | "visit.denied" /* data.who, how: a provider vouched for someone the environment's access doesn't let in; once in ten minutes a person (not notified by default) */ | "alert.route" /* data.route, method?, kind ("errors" | "latency"), value, threshold, requests: one of run.alerts.routes past its threshold over five minutes; its alert.resolved names route, method and kind (notified by default) */ | "alert.log" | "error.regressed" /* data.fingerprint, kind, name: an error marked resolved seen again (notified by default) */ | "error.new" /* data.fingerprint, kind, name: an error (a stack trace or an error line) the environment's log has never had, once ever; its type, never its message (notified by default) */ | "cron.failed" | "job.failed" | "domain.active" | "domain.expiring" | "domain.expired" | "domain.tls_failed" | "volume.backup_failed" /* data.error: the daily backup failed (notified by default) */ | "volume.full" /* data.used_bytes, size_gb, pct: past 90% of its size, once until it's under 80% (notified by default) */ | "data.copy_expiring" /* data.copy, database, ends_at: a copy that follows its source is a day from being ended as abandoned (notified by default) */ | "data.copy_slot_left" /* data.copy, database, tries, error, sql: a followed copy's end failed to drop the source's replication slot 3 times in a row (about 20 minutes), once; sql is what to run on the source by hand (notified by default) */ | "data.link_stopped" /* data.link, saved, name, maker, why ("service" | "database"), database (a linked Postgres' ref): a saved query's link stopped reading because its maker can't any more (README, "Data tab"), once a day a link at most, never the query's text (notified by default) */ | "data.copy_cutover_recovered" /* data.copy, database, outcome ("put_back" with put_back: what it had stopped; "redeployed" or "failed" with said): a cutover whose process stopped, finished by the minute's pass: before the follow ended, what it stopped is put back and the copy follows again; after, the environment is redeployed on the target and served (the timeline only) */ | "form.submitted" /* data.form, submission, fields: a static site's form kept a submission; its fields' names, never their values */ | "check.down" /* data.check, path, http_status, error, failures: an uptime check failed fail_after times in a row (2), once until it's up again (notified by default) */ | "check.slow" /* data.check, path, ms, slow_ms: two passes in a row slower than its slow_ms, once until one isn't (notified by default; a warning on-call) */ | "heartbeat.missed" /* data.heartbeat, last_ping_at, every_s: no ping within its period and grace, once until the next (notified by default) */ | "alert.slo" /* data.indicator (availability or latency), burn_rate, window (1h or 6h), objective: its error budget burning fast (notified by default) */ | "alert.anomaly" /* data.kind (traffic, errors, latency), value, usual: the last hour against the median of the same hour of the week over the last four weeks (two at least), with `alerts.anomaly` on (notified by default) */ | "alert.csp" /* data.directive, blocked, path: a CSP directive the environment's reports never named blocked something (`csp_reports`), once a directive (not notified by default) */ | "link.revoke_failed" /* data.kind, ref, tries, failing_since; environment "": a link's old credential (rotated, or unlinked) has failed to be revoked for an hour, once (roll keeps trying hourly; not notified by default). A deleted service's, or one's that moved since, is the project's it was in: service "", data.service, project */ | "apps.egress_ips.changed" /* data.project, ips, was; service and environment "": the addresses services connect out from (GET /v1/apps/egress-ips) differ from what the last start saw, once per project with services (not notified by default) */ | "attack.mode" /* data.requests, per_minute, until: attack mode went on by itself (`attack_mode`) */ | "deploy.started" /* data.revision, trigger, reused: a deploy's build began (an earlier build's image when reused): webhooks and chat can say "building…" */ | "scale.out" | "scale.in" /* data.from, to, reason (requests at its concurrency, CPU/memory/p95 against its target, its backlog, fewer requests): the instances it scaled between, a run of steps the same way one event (Render's scaling events) */ | "instance.crashed" /* data.instance, reason (an exit code, OOM, a failed health check): one instance's crash, not only a loop of them */ | "deploy.vulnerable" /* data.critical, high, new, ids (up to 5): a scan found advisories at high or worse that the deployment's last scan (else the environment's one before) didn't have */ | "deploy.skipped" /* data.revision, tag: a push whose message said [skip ci] (the timeline only) */ | "alert.resolved" /* data.alert: which alert cleared (data.metric too for alert.metric); sent to targets that get that alert */ | `audit.${string}` /* changes people made: what /activity lists */; service: string; environment: string; deployment: string | null; data: object };
/** A webhook's body: { type, at, seq, service, environment, deployment, data, title, text, url },
 *  signed as roll code's webhooks are: X-Roll-Signature-256: sha256=hex(HMAC-SHA256(secret,
 *  X-Roll-Timestamp + "." + body)), the timestamp the send time in Unix seconds (a retry is signed
 *  anew), with X-Roll-Event and X-Roll-Delivery (the delivery's id; a retry keeps it).
 *  Slack gets { text }, Discord { content } (mentions off). */
/** A project's monthly limits, US dollars at roll's prices over the calendar month (UTC). Past
 *  `alert_usd`: one `spend.alert` event (service ""; data { project, project_name, usd, limit_usd }).
 *  With either limit set, an hour that cost $1 or more and three times the median of the same hour
 *  of the week over the last four weeks (two weeks of history at least) is one `spend.spike` (service
 *  ""; data { project, project_name, usd, usual_usd, hour }).
 *  Past `hard_usd`: one `spend.limit` event and the project is capped (`capped`): its instances
 *  stop, visitors get a 402 page, deploys, jobs and cron runs are refused, until the month ends or
 *  the limit is raised. */
type SpendLimits = { alert_usd: number | null; hard_usd: number | null; month_usd: number; capped: boolean; account: { limit_usd: number | null; month_usd: number; capped: boolean; billed: boolean } | null /* what the project's account used over all its projects this month, and the most it may (`ROLL_APPS_ACCOUNT_USD`; README "An account's allowance"); `billed`: it has a plan, its use is on its bill, and `capped` is its plan's word (`limit_usd` null); null: no such limit, or roll's own account */ };
/** A project's log drain: its services' runtime output (stdout, stderr, roll's lines), POSTed as
 *  `application/x-ndjson` batches (at most 500 lines or 1 s) of
 *  { t, service, service_name, environment, instance, deployment, stream, text }, signed as
 *  webhooks are (X-Roll-Signature-256, X-Roll-Timestamp, X-Roll-Delivery the batch's id). Best
 *  effort: a batch is tried three times, then dropped; a drain that can't keep up loses its
 *  oldest lines. At most 5 a project. */
type LogDrain = {
  id: string; project: string; host: string; created_at: number; secret?: string;
  sources: ("runtime" | "http" | "build" | "audit" | "traces" | "metrics")[]; // traces: the spans its instances send; metrics: the points they send or roll scrapes (an otlp drain sends them to …/v1/traces and …/v1/metrics beside its …/v1/logs, as OTLP JSON); // runtime: the instances' output and roll's lines about them; http: the access log, a request a line (text: an AccessLine); audit: each audit entry as it's written (stream "system", text JSON {event: "audit.<what>", data: {actor, …}}; a service's own, such as audit.deleted, has environment ""); build: each deploy's build
  environments: string[];     // only these environments' (empty: every one)
  services: string[];         // only these services' (ids; empty: every one)
  previews: boolean;          // preview environments' too (a drain made before this field: true), and a preview's services on roll's own runtime (its `pv-` environment, `service` null: never to a drain narrowed to `services`)
  headers: string[];          // the names of the headers it's sent with (values sealed, never returned)
  metrics?: boolean;          // a search drain's only: each environment's finished minutes and each instance's go to its metrics data stream too
  metrics_stream?: string;    // a search drain's metrics data stream, `metrics-roll.apps.otel-<namespace>`, once it has one
  cluster?: string;           // a search drain's only: the roll search cluster it writes to (the `search` it was made with)
  stream?: string;            // a search drain's only: its logs data stream, `logs-roll.apps-<namespace>`
  format: "ndjson" | "otlp" | "syslog" | "s3" | "search"; // search: ECS documents in a roll search cluster's data stream (made with `search`); ndjson: signed batches of lines; otlp: an OTLP/HTTP JSON ExportLogsServiceRequest to the URL (a collector's /v1/logs); syslog: RFC 5424 over TLS (RFC 5425's octet counting), no headers; s3: an NDJSON object a batch (≤5,000 lines or a minute) at <prefix>/YYYY/MM/DD/HH/<time>-<delivery>.ndjson, PUT signed with SigV4 by its sealed keys
};
// A batch's line: { t, source, service, service_name, environment, instance, deployment, stream, text }.
/** A request through the proxy (`stream: "http"` lines' text, JSON). The path has no query string. */
type AccessLine = {
  method: string; path: string; status: number; ms: number; bytes: number;
  ip: string | null; ua: string; host: string;      // who asked: the address the fleet vouches for, the user agent, the host
  // An instance's answer:
  instance?: string; request_id?: string; cold?: boolean; waited_ms?: number;
  trace?: string;             // with traces on, the proxy's span's trace id: `GET …/traces/{trace}` has its waterfall
  // Or one roll gave itself, before any instance, and why (metered: a failed wake counts as an error):
  by?: "allow_list" | "firewall" | "rate_limit" | "private" | "maintenance" | "wake" | "capped" | "paused" | "not_deployed" | "moving" | "unavailable";
};
/** A volume's backup: a tar in object storage (`apps/volumes/<service>/<env>/<id>.tar`). */
type Backup = { id: string; at: number; size: number };
type MyNotifications = { none: boolean /* none of the project's email */; events: string[] /* only these of what its targets send; empty: all (a resolved alert goes as its alert, any audit entry as "audit") */; environments: string[] /* only these environments' events; empty: every one's (a project's own events, spend, come anyway) */; updated_at?: number /* when it was last set */ };
type NotifyTarget = { id: string; project: string; kind: "webhook" | "slack" | "discord" | "teams" /* a Workflows (…logic.azure.com, …powerplatform.com) or …webhook.office.com URL: an Adaptive Card */ | "googlechat" /* https://chat.googleapis.com/v1/spaces/…: text, no mentions */ | "email" | "pagerduty" | "opsgenie" | "chat" /* cards with buttons through a chat install: only `POST …/chat` makes one */; host: string /* an email target's: who `to` reaches ("the project's owners", "the project's admins", "the project's members", "who started the deploy"; "the project's owner" on one made before `to`) */; to?: "owner" | "admins" | "members" | "author" /* an email target's: a rule, never an address */; events: ("deploy.failed" | "deploy.base_updated" | "rollout.waiting" | "deploy.ready" | "crash_loop" | "deploy.active" | "spend.alert" | "spend.spike" | "spend.limit" | "alert.memory" | "alert.cpu" | "alert.metric" | "alert.errors" | "alert.latency" | "alert.capacity" | "alert.log" | "alert.route" | "visit.admitted" | "visit.denied" | "error.new" | "error.regressed" | "cron.failed" | "job.failed" | "domain.active" | "domain.expiring" | "domain.expired" | "domain.tls_failed" | "volume.backup_failed" | "volume.full" | "data.copy_expiring" | "data.copy_slot_left" | "data.link_stopped" | "form.submitted" | "check.down" | "check.slow" | "heartbeat.missed" | "deploy.vulnerable" | "alert.slo" | "alert.anomaly" | "alert.csp" | "apps.egress_ips.changed" /* the addresses services connect out from changed (not by default) */ | "alert.acked" /* someone acknowledged an open alert (never on pagerduty or opsgenie) */ | "audit" /* every audit.* entry, as the event log has it (never on pagerduty or opsgenie) */)[];
  environments: string[];  // only these environments' events; empty: every one's
  services: string[];      // only these services' (ids); empty: every one's
  previews: boolean;       // preview (ephemeral) environments' events too (an environment named in `environments` always)
  escalate?: { after_min: number; to: string }; // an alert it was sent, still open and unacknowledged after_min on, goes to `to` once ("Escalated: …"; one hop)
  created_at: number; secret?: string };
/** An open alert: one of check.down, heartbeat.missed, deploy.failed and the alert.* kinds, outside
 *  previews. Its id is its incident's (its key and opening event), the same on every node. */
type Alert = { id: string /* alr_… */; seq: number /* its opening event's: what a list's next page is `before` */; kind: string; service: string; environment: string; about: string /* the opening message's title */; opened_at: number; closed_at?: number /* a closed one's: read by id, or listed with state=closed|all */; acked: { by: string; at: number } | null; escalated_at: number | null };
type Delivery = { id: string; event: number; kind: string; status: "pending" | "delivered" | "failed" /* an email with no one to mail (no author roll knows, no one with the role) fails at once, `error` saying why */; attempts: number; code: number | null; error: string | null /* never an address */; at: number };
type RunStatus = "running" | "succeeded" | "failed" | "skipped" | "timed_out" | "canceled";
type CronRun = { id: string; deployment: string; status: RunStatus; exit_code: number | null; started_at: number; finished_at: number | null; attempt: number /* which try of its due time: 1, then up to run.retries more after a failure */ };
/** A one-off command in a fresh container of the active deployment: its variables and project
 *  network, no port, no volume. timeout_s 1–86400 (default 3600). */
type PrivateNetwork = { kind: "wireguard" | "tailscale"; secret: string /* roll://ENV/KEY, never the config or key */; routes: { name: string; target: string }[]; login_server: string | null; status: string /* running, failed: why, waiting for a deploy */ };
type Sandbox = { id: string /* sbx_… */; service: string; environment: string; image: string; cpu: number; memory_mb: number; variables: boolean; network: "none" | "environment"; created_at: number; expires_at: number };
type CopyFollow = { id: string /* the copy's job */; database: string /* the linked Postgres database it copies into */; state: "copying" | "following" | "cutting_over" | "ending" /* ending: its subscription and the source's slot are being dropped, tried again every 10 minutes until both are */; subscription: string /* the subscription's and the source's slot's name, roll_copy_… */; publication: string; made_publication: boolean /* the copy made it (and drops it) */; started_at: number; following_since: number | null; ends_at: number | null /* when the minute's pass ends it as abandoned (7 days after following_since; data.copy_expiring a day before) */; lag: { enabled: boolean; worker: boolean /* its apply worker runs */; received_lsn: string | null; applied_lsn: string | null; behind_bytes: number | null /* between what it received and what it applied */; last_message_at: number | null; apply_errors: number } | null; said: string | null /* what ending it couldn't do, with the SQL to run on the source yourself */ };
type Job = { id: string; deployment: string; command: string; tasks: number; retries?: number /* tries after a task's failure */; parallelism: number /* tasks at once */; status: RunStatus; exit_code: number | null; started_at: number; finished_at: number | null };

type Domain = {
  hostname: string;
  kind: "roll" | "custom";
  /** What the DNS needs: a CNAME to `target` (a subdomain), or the TXT challenge (an apex). */
  record: "cname" | "txt" | "both" | "none"; // both: a shared CNAME target routes, the TXT proves ownership
  status: "pending" | "issuing" | "active" | "failed";
  /** What the user puts in DNS: a CNAME to `target`, or (apex) a TXT `_roll-challenge.<host>` with `token`.
   * A wildcard (`*.example.com`: every name one label under it, after exact domains) has its
   * CNAME on `*.example.com` and its TXT on `_roll-challenge.example.com`. It's refused (400)
   * where custom domains' certificates can't be wildcards (no DNS-01). */
  target: string;
  token: string;
  error: string | null;
  /** The certificate (`ROLL_APPS_TLS`): `none` where nothing issues them (a node without the
   *  edge); for a custom domain `pending` until it's `issued` (Cloudflare for SaaS, or the
   *  edge's own over ACME HTTP-01 once DNS is verified), or `failed`. A roll domain is `issued`
   *  behind the edge. */
  tls: "none" | "pending" | "issued" | "failed";
  /** Why it failed, or what it's waiting for (the provider's words, at most ~300 characters). */
  tls_error: string | null;
  redirect_to?: string | null; // its requests go 308 there (www → apex), path and query kept
  created_at: number;
};
```

A custom domain that is still unverified 7 days after it was added is removed, so the hostname
is free for whoever really owns it. Removing a domain, its environment or its service removes it
from the certificate's provider too.

## Views

roll previews' flows runs on copies of a preview's data (README, "Views"). A view is named in a
`pv-` environment and runs a deployment of it again, at its own URL, with some of the
environment's variables given values of its own:

```ts
interface View {
  name: string;          // [a-z0-9-]{1,40}
  deployment: string;    // the deployment it runs (the body's), never its own
  status: "starting" | "ready" | "failed";
  url: string | null;    // its own URL (`<id>--<slug>.<domain>`); the environment's never serves it
  unreached: string[];   // the environment's link variables the body gave no value of its own: left out of the view, no relay for them on its network
  error?: string;        // with failed: why (its deploy's error, or what ended it)
}
```

- **Runs the image again, never a build.** A no-traffic deployment of the deployment's image
  and settings (the active one is fine), with the given values over the environment's for those
  names. Nothing switches to it: it's never the active deployment, takes none of the
  environment's requests, and isn't something to put live (no `deploy.ready`).
- **Shut in.** Whatever the environment's `egress`, a view's instances run on its closed network
  (`roll` with no host listed: roll's databases through the relays of the links whose variables
  the body overrides, nothing outside roll), with the environment's `untrusted`, and without
  `ROLL_PREVIEW_KEY`. Fail closed: every other link variable (apps' own links', roll secrets' keys
  of a linked resource, the names the service's links give, and any other value naming a link's
  relay but roll's own) is left out of it, named in `unreached`, so it never reaches the
  preview's own data through a link it didn't copy. A body value naming this host's loopback is
  reached through its relay, as a link's is. A runtime that can't close
  a network (Fargate) never runs one: the `PUT` is a 409 there.
- **Idempotent by name.** The same name with the same `deployment` and `variables` answers the
  view that's there; another body is a 409 `name_taken`. At most 8 an environment (409
  `limit_reached`: roll previews runs six side by side).
- **Sealed and dropped with it.** Its values are sealed as a rollback view's are, never listed or
  logged, and go with it: on `DELETE`, with its environment or service, and a day after anyone
  last asked for it (`GET`, its URL, a screenshot), which takes what a crashed caller left.
- **Metered with its environment.** Its instances are the environment's own, billed and counted
  with its usage, waking when asked and asleep a minute after the last request.
- **Reached by roll previews' browser on the service's holder.** A screenshot run's
  `ShotOptions.view` names the view: the browser joins that view's instance (once it's `ready`),
  never the environment's live one, through the signed hop `/internal/previews/apps-shot-view`
  (a holder that predates views answers 404 there, never the live instance).
- Every `…/views/{name}` route runs on the service's owner, as every `/v1/apps/services/{id}/…`
  route does, and is the operator's alone (roll previews in process): a grant, a token or a
  signed-in person gets a 403.

## Public traffic

Requests to a service's hostname (`<slug>.<domain>`, a custom domain, or locally the service's
own port) are the service's, not the API's: they reach the waking proxy, never the gate. The
proxy adds `X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host` and `X-Request-Id`, and
strips `X-Roll-*` request headers. A service that can't wake in `wake_timeout` answers 503 with
`Retry-After: 5` and a small page; a service with no deployment answers 404 with a page that
says so.

A 200 whose app lets a shared cache keep it (`CDN-Cache-Control: max-age=N`, else
`Cache-Control: s-maxage=N`, with `stale-while-revalidate=M` honoured; never with `private`,
`no-store`, `no-cache`, `Vary: *`, `Set-Cookie`, a body over 1 MiB or of unknown length) answers
the environment's next GET or HEAD of the same path and query (and the headers it `Vary`s on)
from the owner's cache, before anything wakes: `X-Roll-Cache: HIT`, `STALE` (fetched again in the
background), or `MISS` when it was just kept, with `Age`. A request with `Authorization`, a
deployment's own URL, a gradual rollout and a preview's feedback page never use it. A new live
deployment empties it, and so does `POST …/cache/purge` (all of it, some paths, or some tags).
An answer's tags are its `Cache-Tag`, `Netlify-Cache-Tag` and `Vercel-Cache-Tag` (comma-separated)
and `Surrogate-Key` (space-separated), at most 128, matched in any case; those headers never reach
a visitor, kept or not.

`GET /_roll/oauth/start?to=<authorize URL>` on a preview's (`pv-…`) own host, after the
environment's gate (a stranger gets its 401 or sign-in): roll previews' sign-in a page starts
(docs/previews.md, "OAuth callbacks"): 302 to the authorize URL with its `state` wrapped, else a
400 page saying why (another method, a deployment's URL, a fork's preview, a `to` roll previews
refuses), never a `Location`; `Cache-Control: no-store`, `Referrer-Policy: no-referrer`. On any
other environment it's the app's path. A `pv-` environment's app's 3xx on its own host has its
`Location` wrapped the same way when it's such an authorize URL of a trusted preview's; nothing
else in it changes.

`POST /_roll/awake/{id}/{env}/{token}?instance=&for=` on the apps listener (a web service's
instances' `ROLL_AWAKE_URL`, sealed; the environment's `rlr_` instance token): the instance named
isn't suspended, put to sleep or scaled in for `for` seconds (1–900, default 60; a longer hold
stays), on the service's owner. `{held_until}` (unix ms); a wrong token or an instance that isn't
awake, 404; a missing instance or another `for`, 400.

`POST /_roll/otlp/{id}/{env}/{token}/v1/{traces|logs|metrics}` on the apps listener (any host;
not the API) takes an environment's traces, log records and metrics from its instances: OTLP/HTTP
`ExportTraceServiceRequest`, `ExportLogsServiceRequest` or `ExportMetricsServiceRequest`, protobuf
(`application/x-protobuf`) or JSON (`application/json`), gzip or not, at most 8 MiB; 200 with an
empty export response. The token in the path is the credential (`traces: true` sets a sealed
`OTEL_EXPORTER_OTLP_ENDPOINT` to it); any other is a 404. A `Content-Length` over 8 MiB is a 413
before anything is read. An environment has two exports on a node at once (from its body's first
byte to the end of its read), a project four whose bodies are coming in, and a node reads one a CPU
at once, at most 16, once their bodies are in; past them, 503 with `Retry-After: 1` (OTLP's SDKs
send it again). A body not sent in 30 seconds, or coming slower than 64 KiB/s past its first
second, is a 408.

`POST /_roll/profiles/{id}/{env}/{token}?deployment=&instance=` on the apps listener (any host; not
the API) takes one pprof profile (gzip or not, at most 1 MiB) from an environment's instances, and
`POST /_roll/profiles/{id}/{env}/{token}/push.v1.PusherService/Push` Pyroscope's push (Connect,
`application/proto`, with `Content-Encoding: gzip` or not; at most 4 MiB as sent and 8 MiB
unpacked, its profiles gzip or not, labelled `roll_deployment` and `roll_instance`). The token is
the environment's `rlr_` instance token (`run.profiling` sets a sealed `ROLL_PROFILE_URL` to the
first); any other is a 404, as is any push while `run.profiling` is off or once the service is
deleted. A CPU profile (`cpu`, else `wall`, else `samples` times a period in nanoseconds) or a heap
profile (`inuse_space`) is kept, `{kept: "cpu" | "heap"}`; anything else, 400; over 120 profiles a
minute an environment, 429. An environment keeps at most 1 GiB of profiles (each counted as at
least 4 KiB): its oldest hours are deleted to make room, and once the current hour's alone are that
much, 429 until the next.
