# roll packages (design)

roll packages is an OCI registry under roll code's owners. People and orgs push container images,
multi-arch indexes and any other OCI artifact (Helm charts, WASM modules, signatures, SBOMs, attestations)
to `<host>/<owner>/<name>`, and pull them with the tools they already use:

```sh
docker login roll.sh -u ada --password-stdin <<< "$ROLL_TOKEN"
docker push roll.sh/acme/api:1.4.0
helm push chart-0.3.0.tgz oci://roll.sh/acme/charts
oras attach roll.sh/acme/api:1.4.0 --artifact-type application/spdx+json sbom.spdx.json
```

An owner's page has a **Packages** tab, each package has a page at `/packages/<owner>/<name>`, and a
repo's page lists the packages linked to it. roll apps deploys an image from roll's own registry
without a registry login.

The HTTP contract (both `/v2` for registry clients and `/v1/packages` for the dashboard, `roll` and
MCP) is [http-api.md](http-api.md). This file is the design: what is decided, and why.

- [What it is](#what-it-is)
- [Names](#names)
- [Hosts](#hosts)
- [Auth](#auth)
- [Who may do what](#who-may-do-what)
- [Data model](#data-model)
- [Blobs and uploads](#blobs-and-uploads)
- [Manifests, tags and referrers](#manifests-tags-and-referrers)
- [Deleting, retention and garbage collection](#deleting-retention-and-garbage-collection)
- [Visibility and repos](#visibility-and-repos)
- [What people see](#what-people-see)
- [On the fleet](#on-the-fleet)
- [Metering](#metering)
- [roll apps](#roll-apps)
- [Limits](#limits)
- [Security](#security)
- [Surfaces](#surfaces)
- [Tests](#tests)
- [Out of scope in v1, and what later formats reuse](#out-of-scope-in-v1-and-what-later-formats-reuse)

## What it is

- The [OCI Distribution Specification v1.1](https://github.com/opencontainers/distribution-spec):
  pull, push (monolithic, chunked and streamed uploads), cross-repository mounts, tag listing,
  manifest and tag deletion, and the referrers API. Docker's own media types (schema 2 manifests
  and manifest lists) are accepted beside OCI's; Docker schema 1 is refused.
- Docker's token authentication (`WWW-Authenticate: Bearer realm=…`), with roll tokens as passwords.
  Anonymous pulls of public packages.
- Two crates:
  - `crates/oci-proto`: the wire format with no I/O: digests and the streaming hasher, the
    reference grammar (names, tags, digests), media types, manifest and index parsing and
    validation with bounds, `Range`/`Content-Range`, token scopes (`repository:acme/api:pull,push`),
    the `WWW-Authenticate` challenge, the error body and codes, `Link` pagination.
  - `crates/packages-control`: the store (on `crates/code-sql`), blobs and uploads on
    `pg_storage::Objects`, the `/v2` and `/v1/packages` routers, the registry tokens, garbage
    collection, retention and metering. It knows no roll code type: who an owner is, who a caller
    is and what a repo is come through traits rolld implements (`Owners`, `Credentials`), as
    roll secrets learns about products through `LinkProvider`.
- rolld wires it in `crates/rolld/src/packages.rs`, as product `packages` (`ROLL_PRODUCTS`). It
  needs roll code (owners): `ROLL_PRODUCTS` naming `packages` without `code` refuses to start,
  and the default set has both.

## Names

```
<host>/<owner>/<name>[:<tag> | @<digest>]
```

- `<owner>` is a roll code owner, a person's handle or an org's name (`code_control::names::owner`:
  1–39 of `a-z`, `0-9` and single hyphens). Stored by the owner's id (`own_…`): a rename moves every
  package with it. Registry clients can't follow a rename, so the old name answers `NAME_UNKNOWN`;
  `/v1/packages` answers an old owner name 308 to the new one, as roll code's routes do.
- `<name>` is one to four components joined by `/`, each matching OCI's
  `[a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*`, at most 200 characters in all. Slashes are allowed
  (`acme/shop/api`, `acme/shop/web`: one repository's several images) because CI pipelines and
  other registries use them. No component may be `blobs`, `manifests`, `tags`, `referrers` or
  `uploads`, so a `/v2` path always parses one way (right to left: the last known route suffix ends
  the name). Names are lowercase; a name that isn't is `NAME_INVALID`, never folded.
- The full name `<owner>/<name>` is what roll-access rules, the CLI and the dashboard call a
  package. In `/v1/packages` paths the name is one percent-encoded segment (`shop%2Fapi`).
- `<tag>` is `[a-zA-Z0-9_][a-zA-Z0-9._-]{0,127}`. `<digest>` is `sha256:<64 lowercase hex>`; other
  algorithms are `DIGEST_INVALID` in v1 (sha512 is optional in the spec).
- `v2` and `packages` become reserved owner names on both sides
  (`crates/code-control/src/names.rs`, `apps/dashboard/src/lib/reserved-names.ts`): the dashboard's
  host serves `/v2/…` and `/packages/…` at the top level.

## Hosts

`<host>` is roll's registry URL, `ROLL_PACKAGES_URL`, decided once at startup like the git URL
(`default_git_url` in `crates/rolld/src/main.rs`):

| Where | `ROLL_PACKAGES_URL` unset means | Example |
| --- | --- | --- |
| The edge (`ROLL_EDGE=1`) | `https://<ROLL_EDGE_DOMAIN>` | `roll.sh/acme/api` |
| `ROLL_WEB_URL` set | that URL (the dashboard proxies `/v2/` in dev) | `localhost:3000/acme/api` |
| Neither | rolld's public API address | `localhost:7070/acme/api` |

- **The edge** routes `/v2` and `/v2/…` on the dashboard's host to rolld's router unprefixed, the
  way it routes `/<owner>/<repo>.git`: `roll_edge::hosts::is_registry_path` beside `is_git_path`,
  and a `Host::Dashboard if is_registry_path(..) => Target::Router(api)` arm in
  `crates/rolld/src/edge.rs`. `api.roll.sh/v2/…` works as well (`Host::Api` is the whole router).
- **Cloudflare and big bodies** (a concrete reason to add a host). `roll.sh` is proxied by
  Cloudflare, which refuses request bodies over 100 MB (200–500 MB on paid plans), and Docker
  pushes a layer as one streamed `PATCH`. So on a deployment behind Cloudflare, an upload's
  `Location` names a host Cloudflare doesn't proxy: `ROLL_PACKAGES_DATA_URL`, on roll cloud
  `https://oci.<region>.roll.sh` (a DNS-only name to the region's NLB, TLS by the edge's own
  certificates, a new `Host::Oci` in `roll_edge::hosts` that serves only `/v2/…`). Clients follow
  an absolute `Location` but don't send their registry token to another host, so the Location
  carries the upload's own capability (`?_t=`, below). Blob `GET`s may answer `307` to the same
  host for the same reason (Cloudflare's terms on serving large binaries), with a capability for
  that one blob. Unset (self-hosted, local), every `Location` is relative and nothing redirects.
  The image name stays `roll.sh/<owner>/<name>` either way: clients never see the data host in a
  name.
- **Docker and plain HTTP**: Docker treats `localhost` and `127.0.0.0/8` registries as insecure
  without configuration, so local development works over `http://`. Another plain-HTTP address
  needs the client's `insecure-registries`.
- **The dashboard's dev server**: a server route `apps/dashboard/src/routes/v2/$.ts` passes every
  method through to rolld's `/v2/…`, like `git-proxy.ts` does git: bodies streamed both ways, never
  buffered. It forwards `authorization`, `content-type`, `content-length`, `content-range`,
  `accept`, `range`, `docker-content-digest`, `user-agent`, and returns every response header but
  hop-by-hop ones, **keeping `content-length`** (a `HEAD` on a blob answers its size there, unlike
  git's responses) and `location`, `range`, `docker-content-digest`, `docker-upload-uuid`,
  `www-authenticate`, `link`, `oci-subject`, `oci-filters-applied`. It never follows redirects.
  In production the edge routes `/v2/` straight to rolld and this never runs. `/v2/token` is part
  of the same pass-through.

## Auth

### The token flow, step by step

1. A client asks `GET /v2/` (or any `/v2/…` route) with no `Authorization`. A route that needs a
   caller answers `401` with
   `WWW-Authenticate: Bearer realm="<url>/v2/token",service="<host>"[,scope="repository:acme/api:pull"]`.
   The realm comes from `ROLL_PACKAGES_URL` only, never from the request's `Host` or
   `X-Forwarded-*`: a client sends its password to the realm.
   A `GET`/`HEAD` of a **public** package with no `Authorization` is answered directly (`curl`
   works), and the client never needs a token for it.
2. The client asks the realm: `GET /v2/token?service=<host>&scope=repository:acme/api:pull,push`
   with `Authorization: Basic <user:password>` (or none, anonymously), or `POST /v2/token` with an
   OAuth2 form (`grant_type=password`, which containerd tries first). The username is ignored
   (Docker insists on one: use your handle); the password is one of:
   - a roll token: a scoped token (`rlt_…`), an OAuth access token (`rlo_…`), a person's own token
     (an `rlt_` with a user) or a workload's (CI's OIDC exchange);
   - a roll code owner token (`rlc_…`); an agent's (`agent:<name>`, a bot's, its turns' too) only
     while bots' full access is off (rolld's `ROLL_BOTS_FULL_ACCESS`): a registry login carries
     neither the bot's rights nor its turn's lowering. **Changed** (2026-12, #3120, full access on by
     default): a bot's token no longer logs in to the registry (`401`); give it a scoped token
     (`rlt_…`) instead;
   - the operator's token.
   rolld's gate takes grant tokens from `Basic` already (`roll_auth::grant_credential`): it decides
   the request with roll-access (the row for `/v2/token`) and puts `roll_auth::Grant` (and
   `SignedIn` for a person's own token) on it. Everything else packages resolves itself through
   `Owners::caller`, which is roll code's `Code::caller` (owner tokens, the operator's token).
   A review app's (`rla_…`) or an agent machine's (`rlg_…`) token is refused (`401`).
3. For each scope asked for, the endpoint grants the subset of actions the caller may do now
   ([Who may do what](#who-may-do-what)): a scope for a package it can't read is granted nothing,
   with no error, so the answer never says whether a private package exists. `delete` is never
   granted implicitly by `*`.
4. It mints `rlpk_…` (roll's checksummed secret format, 256 random bits), stores its SHA-256 with the caller's
   **credential handle**, the granted access and `expires_at` = now + 300 s, and answers
   `{token, access_token, expires_in: 300, issued_at}`. A wrong password is `401 UNAUTHORIZED`. An
   anonymous token is the constant `rlpk_anonymous`, stored nowhere: it stands for no caller.
5. The client calls `/v2/…` with `Authorization: Bearer rlpk_…`. **Every request** looks the token
   up by its hash and then **re-resolves its credential handle as it is now**:

   | Handle | Re-resolved through | Fails when |
   | --- | --- | --- |
   | `grant:<tok_…>`, `grant-ro:<tok_…>` | `Credentials::grant(id)`: the grant as the gate would build it for this request now (its standing, rules, guardrails; for a person's own token their `SessionGrant` and the person); `grant-ro` keeps only its read rules (a read-only secret) | revoked, expired, suspended, idle past policy, the person can't sign in |
   | `code:<own_…>:<SHA-256 of the token>` | roll code's token table: the owner token by its hash, still the owner's | the token was revoked or the owner suspended |
   | `admin:<SHA-256 of the operator token>`, `admin:open` | the operator tokens configured now (`ROLL_ADMIN_TOKEN`, roll code's); `admin:open` while the daemon still runs without one | the operator token changed |
   | `apps:<svc_…>` | roll apps' trust rule ([roll apps](#roll-apps)) | the service is gone, or its project no longer trusts the owner |
   | `apps-push:<svc_…>` | the same rule, writing ([roll apps](#roll-apps), "Pushing") | the same |

   Then it asks again whether that caller may do the request's action on the package now. The
   minted token is a ceiling and a handle, never a decision kept. So a revoked grant, a removed org
   member or a package made private stops working on the next request, not at the token's expiry.
   A request already streaming finishes; nothing it uploaded can be committed afterwards, because
   the upload's final `PUT` is a request of its own.
6. A token past `expires_at`, or one whose scope lacks the action, answers `401` with a fresh
   challenge naming the scope (clients fetch a new token and retry). A caller who may read but not
   do the action answers `403 DENIED`; a caller who may not read answers `404 NAME_UNKNOWN`
   (private packages don't exist for strangers).

- Registry tokens are never logged, never in an error, never in an access line (rolld logs route
  patterns), and expire rows are swept hourly. `rlpk_` is in roll's secret patterns
  (`roll_access::find_secrets`), so one found in a landing is deleted at once like any leaked
  token.
- A grant token sent directly to a `/v2` route (`Bearer rlt_…`, or `Basic` with one as the
  password, which some clients do preemptively) works too: the gate decides it with the `/v2/`
  prefix row and packages asks `Grant::allows` for the package (below). It's looked up on every
  request, as every grant is.
- The dashboard never calls `/v2`: it reads `/v1/packages` with the person's session.

### roll-access

`packages` is a new product in `roll_auth::scope::PRODUCTS`. A rule names packages by full name
(`{"id": "acme/api"}`), or `*`. Packages aren't workspace resources in v1, so a project-scoped rule
never reaches one ([out of scope](#out-of-scope-in-v1-and-what-later-formats-reuse)).

| Registry action | roll-access action |
| --- | --- |
| `pull` (manifests, blobs, tags, referrers) | `read` |
| `push` (uploads, mounts, manifests, tags) | `write` |
| `delete` (a manifest by digest, a blob) | `delete` |
| untagging (`DELETE /v2/…/manifests/<tag>`) | `write` |

- `/v2/token` has its own row (`read`, any grant): the gate checks only that the grant is live, and
  the endpoint asks `Grant::allows(&Resource { product: "packages", id: Some("acme/api"), .. },
  action)` for every action of every scope, and for a person's own token also what the person may
  do ([below](#who-may-do-what)).
- Every other `/v2/…` route is one prefix row `* /v2/` (product `packages`, by method, any grant),
  listed in `crates/roll-access/src/prefix-reviewed.txt`, because a name's depth varies and the
  catalogue matches fixed shapes. The product then asks `Grant::allows` with the package the path
  names and the action above, on every request. This is the pattern "products see a `Grant` and
  ask `Grant::allows` for the resource inside one request", not a second permission system.
- `/v1/packages/…` routes have ordinary rows: [http-api.md](http-api.md), "Access catalogue".
- A rolld resolver (`crates/rolld/src/access.rs`) registers kind `package`: the path's
  `{owner}`/`{name}` joined with `/`, the name percent-decoded, lowercased; an unknown package is
  `None` (404).

## Who may do what

A package takes its permissions from its owner, as roll code's repos do
(`Code::repo_permission`): there are no per-package collaborators in v1.

| Caller | read | write (push, tag) | delete, settings (visibility, link, retention, delete, restore) |
| --- | --- | --- | --- |
| anyone, anonymous included | public packages | — | — |
| an org member | the org's base repo permission ≥ read | base permission ≥ write | org owners and admins |
| the owner (a person on their own) | yes | yes | yes |
| an agent token (`agent:<name>`) | as its owner | as its owner | never (`Code::manages` is false for agents) |
| a grant | what its rules allow **and**, for a person's own token, what the person may | same | same |
| the operator | yes | yes | yes |

`Owners::permission(caller, owner_id) -> None | Read | Write | Admin` is
`Code::repo_permission` with `Code::manages` deciding `Admin` (rolld's adapter). Every decision
is made on every request; nothing about a caller is cached.

## Data model

One schema through `crates/code-sql`: `packages.db` under `--home` on a node alone, the system
database's `packages` schema with `ROLL_SYSTEM_DATABASE` (every node shares it, no lease).
Timestamps are unix milliseconds. SQL in SQLite's dialect.

```sql
-- A package: one name under one owner.
CREATE TABLE IF NOT EXISTS packages (
    id TEXT PRIMARY KEY,                 -- pkg_<12 base32>
    owner_id TEXT NOT NULL,              -- roll code owner (own_…)
    name TEXT NOT NULL,                  -- below the owner: `api`, `shop/web`
    visibility TEXT NOT NULL DEFAULT 'private',   -- private | public
    follows_repo INTEGER NOT NULL DEFAULT 0,      -- 1: visibility is the linked repo's, read at each request
    repo_id TEXT,                        -- a linked roll code repo of the same owner, or NULL
    linked_by TEXT,                      -- who linked it (an identity, as pushed_by), NULL when not linked
    linked_at INTEGER,
    description TEXT,                    -- set by hand; NULL: from the newest tagged version's annotations
    untagged_days INTEGER,               -- retention: delete untagged versions older than this; NULL keeps them
    kind TEXT NOT NULL DEFAULT 'container',      -- container | helm | wasm | artifact: the newest tagged version's
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    published_at INTEGER,                -- its first manifest; NULL: never listed (an abandoned first push)
    updated_at INTEGER NOT NULL,         -- its last push
    deleted_at INTEGER,                  -- in the trash: restorable until deleted_at + 7 days
    deleted_by TEXT,
    UNIQUE (owner_id, name)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS packages_repo ON packages (repo_id);
CREATE INDEX IF NOT EXISTS packages_deleted ON packages (deleted_at);

-- Content: one row per digest, one object per row. Shared by every package that links it.
CREATE TABLE IF NOT EXISTS blobs (
    digest TEXT PRIMARY KEY,             -- sha256:<hex>
    object_key TEXT NOT NULL UNIQUE,     -- packages/b/<blob id>; never reused
    size INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    unreferenced_at INTEGER              -- NULL while any package links it; when the last link went (quarantine)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS blobs_unreferenced ON blobs (unreferenced_at);

-- Which package may serve which blob: the only way a blob is reachable through /v2.
CREATE TABLE IF NOT EXISTS package_blobs (
    package_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    linked_at INTEGER NOT NULL,          -- touched by every write that relies on the link
    PRIMARY KEY (package_id, digest)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS package_blobs_digest ON package_blobs (digest);

-- A manifest or index in a package (a "version" when it isn't another index's child).
CREATE TABLE IF NOT EXISTS manifests (
    package_id TEXT NOT NULL,
    digest TEXT NOT NULL,                -- of the exact bytes pushed; the bytes are blob `digest`
    media_type TEXT NOT NULL,
    artifact_type TEXT,                  -- artifactType, else the config's media type for non-images
    kind TEXT NOT NULL,                  -- image | index | helm | wasm | signature | sbom | attestation | artifact
    subject TEXT,                        -- the digest it refers to (referrers API), or NULL
    size INTEGER NOT NULL,               -- the manifest's own bytes
    total_size INTEGER NOT NULL,         -- manifest + config + layers; an index: + its children's, each once
    platforms TEXT NOT NULL DEFAULT '[]',        -- JSON [{os, architecture, variant?}]
    annotations TEXT NOT NULL DEFAULT '{}',      -- JSON: the kept org.opencontainers.image.* keys
    pushed_at INTEGER NOT NULL,
    pushed_by TEXT NOT NULL,             -- JSON identity {kind, name}
    pulls INTEGER NOT NULL DEFAULT 0,
    last_pulled_at INTEGER,
    PRIMARY KEY (package_id, digest)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS manifests_subject ON manifests (package_id, subject);
CREATE INDEX IF NOT EXISTS manifests_pushed ON manifests (package_id, pushed_at);

-- What a manifest references inside its package (config, layers, an index's children).
CREATE TABLE IF NOT EXISTS manifest_refs (
    package_id TEXT NOT NULL,
    manifest TEXT NOT NULL,
    child TEXT NOT NULL,
    role TEXT NOT NULL,                  -- config | layer | manifest
    PRIMARY KEY (package_id, manifest, child)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS manifest_refs_child ON manifest_refs (package_id, child);

CREATE TABLE IF NOT EXISTS tags (
    package_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    digest TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    updated_by TEXT NOT NULL,            -- JSON identity
    PRIMARY KEY (package_id, tag)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS tags_digest ON tags (package_id, digest);

-- An upload session: state in the database, bytes in object storage, so any node continues it.
CREATE TABLE IF NOT EXISTS uploads (
    id TEXT PRIMARY KEY,                 -- upl_<26 base32>: unguessable, it's in a URL
    package_id TEXT NOT NULL,
    principal TEXT NOT NULL,             -- the credential handle that started it, re-resolved on each of its requests
    capability_hash TEXT,                -- SHA-256 of the Location's `_t`, when uploads go to the data host
    offset INTEGER NOT NULL DEFAULT 0,   -- bytes received; compare-and-set by every chunk
    parts INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL          -- an upload untouched for 24 h is dropped
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS uploads_package ON uploads (package_id);
CREATE INDEX IF NOT EXISTS uploads_updated ON uploads (updated_at);

CREATE TABLE IF NOT EXISTS upload_parts (
    upload_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    object_key TEXT NOT NULL UNIQUE,     -- packages/b/<blob id>: a part may become the blob itself
    start INTEGER NOT NULL,
    size INTEGER NOT NULL,
    sha256 TEXT NOT NULL,                -- of this part's bytes
    PRIMARY KEY (upload_id, seq)
) WITHOUT ROWID;

-- Registry tokens and capabilities, by hash. Never the token.
CREATE TABLE IF NOT EXISTS tokens (
    hash TEXT PRIMARY KEY,
    kind TEXT NOT NULL,                  -- bearer | upload | blob
    principal TEXT NOT NULL,             -- credential handle (Auth, step 5)
    access TEXT NOT NULL,                -- JSON [{"name": "acme/api", "actions": ["pull"]}] (upload/blob: the one package)
    target TEXT,                         -- upload: its id; blob: its digest
    internal INTEGER NOT NULL DEFAULT 0, -- roll's own pulls (roll apps): not egress
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS tokens_expires ON tokens (expires_at);

-- Pulls a day (a version page's chart, the list's counts) and bytes served an hour (metering).
CREATE TABLE IF NOT EXISTS pulls_daily (
    package_id TEXT NOT NULL,
    day TEXT NOT NULL,                   -- YYYY-MM-DD, UTC
    pulls INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    PRIMARY KEY (package_id, day)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS egress_hourly (
    owner_id TEXT NOT NULL,
    hour INTEGER NOT NULL,               -- ms at the start of the hour
    bytes INTEGER NOT NULL,              -- served to anyone but roll itself
    internal_bytes INTEGER NOT NULL,     -- served to roll apps' minted pulls
    PRIMARY KEY (owner_id, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS stored_hourly (
    owner_id TEXT NOT NULL,
    hour INTEGER NOT NULL,
    bytes INTEGER NOT NULL,              -- distinct blobs linked to the owner's packages, trash included
    PRIMARY KEY (owner_id, hour)
) WITHOUT ROWID;
-- Which day's usage each owner was recorded to billing for (Billing::record is by key anyway).
CREATE TABLE IF NOT EXISTS metered_days (
    owner_id TEXT NOT NULL,
    day TEXT NOT NULL,
    PRIMARY KEY (owner_id, day)
) WITHOUT ROWID;
```

Counters (`pulls`, `pulls_daily`, `egress_hourly`) are kept in memory per node and flushed every
30 s with `INSERT … ON CONFLICT DO UPDATE SET n = n + excluded.n`: additive, so nodes never
contend and a lost flush loses at most 30 s of counts (counts aren't money until a day is
recorded; [Metering](#metering)).

## Blobs and uploads

- **One object per blob, never rewritten.** A blob is stored at `packages/b/<blob id>` where the
  id is a fresh `<48-bit ms timestamp><80 random bits>` in base32: unique, never reused, and its
  age is readable from its key (the orphan scan needs no object metadata, which `Objects::list`
  doesn't return). Content addressing lives in the `blobs` table (digest → object key), so a
  finished upload never copies its bytes to a digest-named key.
- **A chunk is a part object.** Each `PATCH` (and a `PUT`'s final chunk) streams its body into a
  new `packages/b/<blob id>` with `Objects::upload` (multipart, 8 MiB parts) while hashing it and
  counting bytes. The body is never buffered whole, and nothing is sized from `Content-Length` or
  `Content-Range`: they're compared with the bytes that actually arrived. The stream stops past
  the blob limit (`ROLL_PACKAGES_MAX_BLOB_BYTES`, default 10 GiB, counting the upload's offset).
  Then **one write** checks `uploads.offset` still equals the chunk's start (compare-and-set),
  inserts the `upload_parts` row and moves `offset`. A lost race or an out-of-order chunk deletes
  its part object (nothing references it) and answers `416`. A node dying mid-chunk commits
  nothing; the client asks `GET …/uploads/<id>` (on any node) for the offset and resumes. The part
  object it left is the orphan scan's.
- **Finishing** (`PUT …/uploads/<id>?digest=`): the digest is parsed first (`DIGEST_INVALID`).
  - One part whose SHA-256 is the digest: that part's object **becomes the blob** (no copy).
  - Several parts: they're streamed in order into a new blob object while hashing (one more
    read and write of the bytes, only for chunked uploads), and the parts' objects are deleted
    after the commit.
  - The digest must match the bytes, or the upload ends with `400 DIGEST_INVALID` and its objects
    are deleted.
  - One write then: the upload's principal re-resolved and still allowed to push; if
    `blobs` already has the digest, the new object is dropped (deleted after commit: no row ever
    named it) and the existing blob is linked; else a `blobs` row is inserted. Linking a blob
    inserts the `package_blobs` row and runs `UPDATE blobs SET unreferenced_at = NULL WHERE
    digest = ?`, which must change one row (a blob deleted in between makes the client upload again:
    `BLOB_UPLOAD_INVALID`). The `uploads` and `upload_parts` rows go in the same write.
  - Monolithic `POST …?digest=` streams straight into one object and finishes the same way.
- **The digest is verified before a blob counts.** A blob row exists only for bytes whose hash was
  computed by roll while they arrived. Nothing reads a blob's bytes back to trust them.
- **Cross-repository mounts** (`POST /v2/<to>/blobs/uploads/?mount=<digest>&from=<from>`): the
  caller needs push on `<to>` and **read on `<from>` now** (asked as a read of `<from>` would be,
  `Grant::allows` included), and `<from>` must link the digest. Then the mount is one write (link,
  revive) and `201`. Anything else (no read on `from`, `from` unknown, the digest not linked there,
  `from` omitted) answers `202` with a new upload session, exactly as if mounting weren't
  supported, so a mount never tells a caller whether another package holds a digest. roll never
  mounts automatically from a digest seen elsewhere.
- **Reads** are scoped to the package: `HEAD`/`GET /v2/<name>/blobs/<digest>` answers only when
  `package_blobs` has `(package, digest)`. A digest that exists in another owner's package is
  `BLOB_UNKNOWN` here. Bytes stream from object storage (a new `Objects::get_stream(key, range)`
  over `object_store`'s `get_opts(..).into_stream()`; `get_range` returns one `Bytes` and must not
  be used for blobs). `Range: bytes=a-b` is honoured (`206`), one range only.
- **Upload sessions** expire after 24 h without a request; the hourly job deletes them, their
  parts' rows, then the parts' objects.

## Manifests, tags and referrers

- **Bytes are the truth.** A manifest is stored as the exact bytes pushed (as a blob, linked to
  the package) and served byte for byte; its digest is the SHA-256 of those bytes, never of a
  re-serialization. `Docker-Content-Digest` is always that digest. A `PUT` by digest whose bytes
  hash to something else is `400 DIGEST_INVALID`.
- **Reading a pushed manifest** (`oci-proto`): the body is read with a 4 MiB cap (`413` past it),
  parsed as JSON with a depth limit, and checked:
  - `schemaVersion` 2; `mediaType`, when present, equals `Content-Type`; the media type is one of
    OCI's manifest or index, or Docker's schema 2 manifest or manifest list. Anything else,
    schema 1 included, is `MANIFEST_INVALID`.
  - At most 1,000 layers, 1,000 index entries, 64 KiB of annotations in all.
  - Every descriptor's digest parses, its `size` is ≥ 0 and ≤ the blob limit.
  - Every config and layer descriptor names a blob **linked to this package whose stored size
    equals the descriptor's** (`MANIFEST_BLOB_UNKNOWN`, or `MANIFEST_INVALID` for a size that
    differs: a descriptor can't make a client fetch a different length than it verifies).
    Each link is touched (`UPDATE package_blobs SET linked_at = ?`, one row) in the manifest's own
    write, so garbage collection can't take it in between ([below](#deleting-retention-and-garbage-collection)).
  - Every index entry names a manifest already in the package (`MANIFEST_BLOB_UNKNOWN`).
  - A `subject` needn't exist (OCI 1.1): the answer carries `OCI-Subject: <digest>`.
  - Non-distributable layers (`…foreign…`/`nondistributable` media types) are accepted without
    their blob and **never fetched**: their `urls` are the publisher's, for clients to follow. roll
    stores nothing for them and counts no size.
- **What roll learns at push** (all bounded): the platform list (an index's `platform` entries; an
  image's from its config blob, read only if ≤ 1 MiB, else unknown), the kind
  (`application/vnd.cncf.helm.config.v1+json` → helm; a WASM config → wasm; cosign's simple
  signing layer or a `.sig` tag → signature; SPDX or CycloneDX artifact types → sbom; in-toto →
  attestation; an index → index; an image config → image; else artifact), the kept annotations
  (`org.opencontainers.image.{title,description,source,revision,version,created,licenses,url,documentation}`,
  from the manifest, then the index, then the config's labels; each value ≤ 4 KiB), and
  `total_size`.
- **Tags** move in the manifest's write (`PUT …/manifests/<tag>`), with `updated_by`. A tag on a
  deleted package is refused (`DENIED`: restore it first).
- **Referrers** (`GET /v2/<name>/referrers/<digest>`): an OCI index of the package's manifests
  whose `subject` is the digest, with their `artifactType` and annotations, filtered by
  `?artifactType=` (`OCI-Filters-Applied: artifactType`). Only the package's own manifests: a
  signature pushed to another package never shows. The fallback tag schema (`sha256-<hex>`) is
  plain tags and needs nothing special.
- **Pulls** are counted on `GET` (not `HEAD`) of a manifest by tag, or by digest when it isn't
  another manifest's child in the package: one `docker pull` of a multi-arch image is one pull.

## Deleting, retention and garbage collection

These follow roll storage's invariants (AGENTS.md "Storage"), with the same shape: a reference
decides, a quarantine waits, a scan only removes what nothing knows.

**Invariants**

1. A blob object is deleted only after its `blobs` row is, and the row only when no
   `package_blobs` row links the digest and it has been unreferenced for 24 h (quarantine).
2. A link is removed only when it's older than 24 h (`linked_at`) and no manifest of its package
   references it (`manifest_refs`) and it isn't itself one of the package's manifests. A push
   uploads layers before its manifest; 24 h covers the slowest push.
3. Every write that relies on a row touches that row in the same transaction, and every delete's
   condition includes the column the touch changes: a manifest `PUT` sets each link's
   `linked_at`; a link insert clears the blob's `unreferenced_at` and requires one row changed.
   So whichever commits first wins and the other sees it, on SQLite (one writer) and on Postgres
   under `READ COMMITTED` (a delete re-checks its row's columns after the lock; it never relies on
   a subquery seeing the other transaction). Write closures may re-run (code-sql), so they only
   touch the database; object deletes happen after the write returns.
4. The orphan scan removes an object under `packages/b/` only when no `blobs.object_key`
   and no `upload_parts.object_key` names it **and** its key's timestamp is more than 24 h old.
   It never deletes by prefix.
5. Bytes are never rewritten or compacted. A deleted blob's digest pushed again gets a new object.

**Jobs** (hourly, on one node: the singleton lease `packages:jobs`; each item is claimed in a write
before it's acted on, so a second runner finds nothing to do):

- expired tokens; uploads idle 24 h (rows first, then objects);
- packages in the trash for 7 days: purged (rows: tags, manifests, refs, links; the blobs follow
  through invariant 1);
- packages created by an upload but never published (`published_at` NULL) after 24 h: purged;
- retention, per package with `untagged_days`: manifests with no tag, older than that, that no
  kept manifest lists as a child, and whose subject (if any) isn't kept: deleted (rows), oldest
  first, at most 10,000 a run;
- the link sweep (invariant 2), then the blob sweep (invariant 1), then the orphan scan (4);
- the hourly stored-bytes sample and the day's metering ([Metering](#metering)).

**Deleting by hand**

- `DELETE /v2/<name>/manifests/<digest>` and `DELETE /v1/packages/…/versions/<digest>`: the
  manifest, its refs and any tags on it go at once. An index's child can be deleted (the spec
  allows it; the dashboard warns that the index's platform stops pulling).
- `DELETE /v2/<name>/manifests/<tag>` and `DELETE /v1/packages/…/tags/<tag>`: untag only.
- `DELETE /v2/<name>/blobs/<digest>`: unlinks it from the package, `202`; refused with
  `405 UNSUPPORTED` while a manifest of the package references it (the conformance suite runs
  with `OCI_DELETE_MANIFEST_BEFORE_BLOBS=1`).
- Deleting a package moves it to the trash for 7 days (its name stays taken; pulls and pushes
  answer `NAME_UNKNOWN`/`DENIED`); managers restore it. Its bytes are still metered while there.
- An owner deleted (a person's account removed) purges its packages at once. An org isn't deleted
  while it holds packages (the same `409 not_empty` as repos and projects).

## Visibility and repos

- A package is **private** when its first push makes it. Its owner's managers make it public
  (`PATCH …/{name}` `visibility`), and every change is in roll's audit log.
- **Linking to a repo.** A package may be linked to one roll code repo **of the same owner**:
  - automatically on a push, when it isn't linked yet and the version names
    `org.opencontainers.image.source` = `https://<web host>/<owner>/<repo>` (`.git` and a trailing
    `/` allowed, also `git.<domain>`, compared case-insensitively) and the pusher may write that
    repo now;
  - by hand (`PATCH` `repo`), by a manager who may write the repo; or unlinked (`repo: null`).
  A push never re-points an existing link. A package can't be linked to another owner's repo:
  that would borrow an audience it doesn't have.
- **Following the repo** (`follows_repo: true`, only while linked): the package is public exactly
  while the repo is, read at each request (`Owners::repo`), so making a repo public publishes its
  images and making it private hides them at once. Writers are the owner's writers either way
  (roll code has no per-repo collaborators: `Code::repo_permission` is per owner). Unlinking
  turns `follows_repo` off and leaves the package **private**, whatever the repo was.
- A linked package shows on the repo's page (`GET /v1/packages/repos/{owner}/{repo}`) to whoever
  can read both.

## What people see

Per package: its versions (tagged and untagged digests), each with its tags, total size,
platforms, when it was pushed and by whom, pull counts; the pull command
(`docker pull roll.sh/acme/api:1.4.0`, `helm pull oci://roll.sh/acme/charts/web --version 0.3.0`,
`oras pull …` by kind); the linked repo; its description (set by hand, else the newest tagged
version's `org.opencontainers.image.description`); its retention; its referrers (signatures,
SBOMs) under the version they refer to. OCI images carry no README, so the package page renders
the description as Markdown, and the linked repo's README is a link away. Exact shapes are
[http-api.md](http-api.md), "Shapes".

## On the fleet

- **No lease for requests.** Everything a request needs is in the shared database and object
  storage, so any node serves any package, and an upload continues on whichever node a client
  reaches next (its state is a row, its bytes are objects). Nothing is routed to an owner node:
  `/v2` and `/v1/packages` are not under `cluster::classify`.
- **One node runs the jobs** (`Cluster::singleton("packages:jobs")`), and each claims items in a
  write, so a change of leader mid-run repeats nothing harmful.
- The in-memory counters are per node and additive.
- rolld's DB budget gets a `packages` share (`crates/rolld/src/cluster.rs`, `DbBudget`).

## Metering

Through `roll_billing` (docs/billing.md, "The usage interface"), **pushed** with
`Billing::record`, by key, when billing is on:

| Item | Key | Quantity | List price |
| --- | --- | --- | --- |
| Stored | `packages:stored:<owner_id>:<YYYY-MM-DD>` | GB-hours that day (the hourly samples' sum) | roll storage's $0.023 / GB-month (÷ 730 per GB-hour) |
| Egress | `packages:egress:<owner_id>:<YYYY-MM-DD>` | GB served that day to anyone but roll itself | roll storage's internet egress, $0.09 / GB |

- The account is the owner's billing account (`Owners::account(owner_id)`): an org's `org_…`, a
  person's `usr_…`. An owner the operator made for roll itself has none (roll's own account):
  nothing is recorded, as for machines.
- Stored bytes are the distinct blobs linked to the owner's packages (packages in the trash
  included), each counted once per owner even when another owner links the same digest: what an
  owner pays doesn't depend on what strangers push.
- Pulls that roll apps makes with its minted token are `internal` and free (traffic inside roll
  is free, as in roll storage's pricing). Everything else is egress, public packages included
  (no discounts).
- A day is recorded once, after it ends (`metered_days` and `Billing::record`'s key both make a
  retry a no-op).
- **Spend cap.** Before a new upload session or a mount, `Billing::check_spend(account)`; a refusal
  answers `403 DENIED` with detail `{"code": "spend_cap_reached"}` (registry clients show the
  message). Pulls are never refused for spend.

## roll apps

Today an image source pulls anonymously or with a login stored per service
(docs/apps/README.md, "Private registries"), and an image on a private or loopback host is refused.
A service whose image is in roll's own registry needs neither:

- `apps_control::integrations::Packages` (set once by rolld, `Apps::set_packages`):
  - `fn host(&self) -> &str`: the registry host (`roll.sh`, `localhost:7070`);
  - `async fn pull(&self, project: &str, service: &str, image: &str) -> Result<Option<Pull>>`,
    `Pull { pinned: String /* host/owner/name@sha256:… */, login: Option<RegistryLogin> }`.
    `None` when the image's registry isn't `host()`. It resolves a tag to its digest **in
    process** (no HTTP, so no SSRF question and no private-host refusal).
- **The trust rule**: a public package pulls with no login. A private package pulls only when the
  service's project's namespace owns the package's owner: the operator's project (no namespace),
  a person's project whose person is the package's owner (and can still sign in), or an org's
  project whose org's code owner is the package's owner. This is the rule `Workspace::trusts`
  uses for repos (`roll_secrets::access::owns_repo`, `crates/rolld/src/secrets.rs`
  `impl Owners for People`). A package of another owner needs a login by hand, as any registry
  does (a person's `rlt_` token with a `packages` read rule). So a person's project moved into an
  org stops pulling the person's private packages without one (and an org's moved out, the
  org's) at its services' next deploy or pull: the refusal says whose the project is now and
  that a login is needed (`rolld/src/packages.rs` `project_note`, the same words for every
  refusal, about the caller's own project only).
- **The login** is a registry token minted for that service: handle `apps:<svc_…>`, `pull` on
  that one package, `internal`, one hour. It goes to dockerd with that pull only
  (`X-Registry-Auth`), as stored logins do, and is never stored by apps. The reaper's pass mints
  the next one before an hour runs out for instances that pull later (the ECR token path,
  `ecr_refresh_pass`, generalized). Every request made with it re-checks the trust rule.
- **Pushing** (`roll deploy --local-image`, docs/apps/README.md "An image built on your
  machine"): `POST /v1/apps/services/{id}/environments/{env}/registry-login` (the deploy's
  action there) answers `Packages::push_login`: the service's own package,
  `<host>/<owner>/<project>/<service>` under the roll code owner the project's namespace stands for
  (a person's own, an org's; an operator's project stands for no one, so it answers `no_registry`
  and the CLI uploads the archive), and a registry token minted for it: handle
  `apps-push:<svc_…>:<actor>` (who asked apps for it), `pull` and `push` on that package only, not
  `internal`, five minutes. Its handle resolves to `Subject::App { push: true }`, which
  `Owners::permission` gives `Write` under the trust rule above (a pull login's, `Read`), asked on
  every request. The CLI gzips each layer, `HEAD`s each blob and sends only the missing ones
  through a started upload's `Location` (the data host, when there's one) in chunks, then puts the
  manifest under a tag of its digest's first 12 characters (so retention of untagged versions
  never takes an image a deployment runs), and deploys `<repository>@sha256:…`, which pulls as any
  roll image does. Pushed versions and tags show as pushed by `apps-push:<svc_…> (<actor>)` (kind
  `roll`); roll apps audits minting the login (`audit.registry.login_made`).
- **A push login only adds** (apps' review 27, finding 2). Every environment of a service gets
  the same token on the same package, and a staging deploy mustn't reach what production runs, so
  `put_manifest` refuses a tag `PUT` that would move an existing tag to another digest, and
  `delete_manifest` refuses any `DELETE`, with `403 DENIED` ("roll apps' push login only adds"),
  for an `apps-push:` caller; it never auto-links the package to a repo either (an image's
  `org.opencontainers.image.source` label could name any of the owner's repos). A tag of a digest's
  start pointing at that digest already (the same image pushed again) is a success. So retention
  of untagged versions can't reach a deployed image through these tokens: they never take a tag
  away. Owners' own tokens and people push, tag and untag as before.
- **Following a tag** uses `pull` too (no manifest `HEAD` over HTTP). Packages calls
  `on_tag(owner/name, tag, digest)` hooks after a tag moves; apps subscribes and checks the
  services following that tag at once, besides its five-minute pass.
- `apps_control::model::private_host` refuses a registry on a private address; an image whose
  registry is exactly `Packages::host()` skips that check, since roll vouches for it and never
  fetches anything a tenant named.
- **Runtimes**: Docker (the default) pulls from `host()`: on one node over `localhost`, on the
  fleet from `roll.sh` (pulls through the data host when it's set). Fargate pulls with
  `repositoryCredentials`, a Secrets Manager secret per credential; roll images there wait (a
  clear refusal: "Fargate can't pull from roll's registry yet; use the Docker runtime or an ECR
  copy").

## Limits

| Limit | Default | Setting |
| --- | --- | --- |
| Blob (layer) size | 10 GiB | `ROLL_PACKAGES_MAX_BLOB_BYTES` |
| Manifest size | 4 MiB (`413` past it) | fixed |
| Config blob read at push | 1 MiB (larger: platform and labels unknown) | fixed |
| Layers / index entries a manifest | 1,000 / 1,000 | fixed |
| Name | 200 characters, 4 components | fixed |
| Tag | 128 characters | fixed |
| Parts an upload | 10,000 | fixed |
| Open uploads an owner | 200 (`429 TOOMANYREQUESTS`) | `ROLL_PACKAGES_MAX_UPLOADS` |
| One request's body | the blob limit, streamed; a request lasting over 6 h is cut | fixed |
| Upload idle | 24 h | fixed |
| Token lifetime | 300 s (roll apps': 1 h) | fixed |
| Tokens minted a credential a minute | 60 (`429`) | `ROLL_PACKAGES_MINT_RATE` |
| Failed logins an address a minute | 10 (`429`, `Retry-After`) | fixed |
| Anonymous requests an address a minute | 600, and ten times as many for blobs (`429 TOOMANYREQUESTS`) | `ROLL_PACKAGES_ANON_RATE` |
| Tag list page | 1,000 (`n` caps lower) | fixed |
| Referrers page | 1,000, or 16 MiB of their manifests (`Link` names the next); without a login each hundred counts as one request more | fixed |
| Trash | 7 days | fixed |

An anonymous `docker pull` of an image with 30 layers asks for three manifests (the tag, the index,
the platform's) and 31 blobs, so one address (an office, a CI provider's exit; an IPv6 one with its
/64) pulls about 190 such images a minute from one node before its first `429`. Signed in, it isn't
counted. A blob's second request, at the data host, isn't either.

Rate limits are per node, each node enforcing its share of the fleet's (`Access::rate_share`'s
rule). A grant's own rate limits apply as on any route.

## Security

- **Hostile manifests.** Size capped before parsing, depth-limited JSON, counts bounded, every
  digest parsed, sizes checked against stored blobs, media types allow-listed, schema 1 refused,
  bytes kept verbatim. `oci-proto` has unit vectors for each refusal and is the only parser.
- **Digest confusion.** A blob row exists only for bytes roll hashed as they arrived; a manifest's
  digest is of its exact bytes; a descriptor's size must equal the stored size; only sha256.
  Served bytes are always the object the row names.
- **No cross-owner leaks.** A blob is reachable only through a package that links it; mounts need
  read on the source now and fall back to an ordinary upload otherwise; the token endpoint grants
  nothing for an unreadable package without saying why; referrers list only the package's own.
- **SSRF-free.** roll fetches nothing a tenant names: foreign layers' `urls` are never followed,
  roll apps resolves roll images in process, and there is no pull-through cache in v1.
- **Allocations** are never sized from `Content-Length`, `Content-Range`, a descriptor's `size`
  or `n`: bodies stream into object storage with a running count, manifests read with a cap.
- **Tokens** are stored only as SHA-256 hashes, looked up on every request with their credential
  re-resolved, never logged (access lines log route patterns; packages' own tracing never logs a
  URL, because data-host Locations carry capabilities in `?_t=`), and `rlpk_` is in roll's secret
  patterns. The realm comes from configuration only.
- **Capabilities** (`?_t=` on a data-host Location) are 256 random bits, stored hashed, bound to
  one upload or one blob of one package, expiring with the upload (24 h idle) or after 10 minutes
  (a blob redirect), and carry the starting caller's handle, re-resolved at each use.
- **Public by accident.** Packages start private; making one public, following a repo and linking
  are managers' calls, audited, and not MCP tools.

## Surfaces

- **`/v2/…`**: the registry ([http-api.md](http-api.md), "Registry").
- **`/v1/packages/…`**: the dashboard, `roll` and MCP ([http-api.md](http-api.md), "Control API").
- **`roll packages …`** (`crates/roll-cli/src/packages.rs`):
  `list <owner>`, `show <owner>/<name>`, `versions <owner>/<name> [--untagged | --tagged]`,
  `tags <owner>/<name>`, `delete <owner>/<name>[:<tag> | @<digest>]` (a whole package asks for its
  name typed), `restore <owner>/<name>`, `visibility <owner>/<name> public|private|repo`,
  `link <owner>/<name> <repo> | --unlink`, `retention <owner>/<name> --untagged-days <N> | off`,
  `login`. `login` reads `GET /v1/packages` for the host, narrows the token the CLI uses to the
  `packages` product (`roll token narrow`'s exchange: an hour at most, `CHILD_MAX_MS`) when it's a
  grant, hands a roll code owner token over as it is, and runs
  `docker login <host> --username roll --password-stdin` with it (podman when docker isn't
  there; `--print` prints the registry and password instead). The operator's token is refused
  there (make a token). `--json` on the reads.
- **MCP** (`crates/roll-mcp/src/tools.rs`, docs/mcp.md): a tool per read route and for deleting a
  version, untagging, retention and restoring; `no-tool.txt` lines for the rest
  ([http-api.md](http-api.md), "MCP").
- **The dashboard**:
  - `/<owner>?tab=packages`: a Packages tab on people's and orgs' pages for everyone
    (`OwnerTab` gains `packages`; `ownerTabs` lists it after Repositories wherever this roll runs
    the registry: the owner page's loader asks `GET /v1/packages/owners/{owner}`, and no answer
    means no tab), read anonymously on the server and again with the viewer's session in the
    browser, like Repositories. Managers see the storage used and the trash there
    (`&view=trash`); an owner's people with nothing pushed yet get the commands that push.
  - `/packages/<owner>/<name>` (`apps/dashboard/src/routes/packages/$owner/$.tsx`; the splat is the
    name, slashes included): Overview (description, pull command, the latest version's platforms,
    the linked repo), Versions (`?tab=versions`, tagged first, untagged behind a filter), and
    Settings for managers (visibility, follow the repo, link, retention, delete). The loader
    looks the package up before anything renders (`notFound()` for a 404, `redirect` 308 for a
    renamed owner), as `public-pages.ts` does for repos.
  - A repo's page: a Packages block for linked packages (`GET /v1/packages/repos/{owner}/{repo}`),
    shown only when there are some.
  - Why not `/<owner>/<repo>/packages` or `/<owner>/-/packages/<name>`: a package isn't inside a
    repo (many aren't linked to one), and `/<owner>/<x>` is the repo frame, which looks `<x>` up as
    a repo in its `beforeLoad`. A top-level `packages` segment mirrors the image name and keeps
    the repo frame untouched.
  - The client is `apps/dashboard/src/lib/packages-api.ts`; `Product` in `roll-api.ts` gains
    `packages`.

## Tests

| Where | What it covers |
| --- | --- |
| `crates/oci-proto` (unit) | names, tags, digests; manifest and index validation (each refusal, hostile counts, schema 1, a size that lies); `Range`; scopes; challenge and error bodies |
| `packages-control/tests/registry.rs` | push and pull an image (streamed, chunked, monolithic); a multi-arch index; tag list pages; referrers with a filter and in pages; mounts with and without read on the source; out-of-order chunk `416`; a digest that lies; an upload continued by a second router over the same database and objects; limits; roll apps' push login only adds (no tag moved or deleted) and names who asked for it |
| `packages-control/tests/auth.rs` | the token flow: anonymous public pull, a private `401` then a token, a scope narrowed to what's allowed, a credential revoked between two requests of one token, a capability Location with no `Authorization`; what an address may ask for before its caller is known |
| `packages-control/tests/gc.rs` | link sweep, quarantine, revival racing the blob sweep, the orphan scan by key age, retention, the trash's purge |
| `packages-control/tests/api.rs` | `/v1/packages`: visibility filtering, settings managers only, linking (same owner, a writer), following a repo, versions' shapes, pulls |
| `packages-control/tests/metering.rs` | a day recorded once; internal pulls free; trash counted |
| `packages-control/tests/pg.rs` (`--docker`) | the GC races and two writers on Postgres (`ROLL_CODE_TEST_DATABASE`) |
| `crates/rolld/tests/packages.rs` (`--docker`) | `docker login` with an `rlt_` token, `docker push`/`pull`, `buildx` multi-arch, `helm push`/`pull`, `oras attach`/`discover`, against a fresh rolld |
| `apps-control/tests/api.rs` | a roll image pulls with a minted pull-only login; another owner's private image is refused; a public one needs none |
| `roll-cli/tests/packages.rs` | the commands against a live API; `login` refuses the operator token |
| `apps/dashboard/src/lib/packages-api.test.ts` | which names are packages; a package's link (slashes kept) and image references; the pull command per kind; the Packages tab (where the registry runs, after Repositories) and its filter in the URL |
| `rolld/tests/auth.rs`, roll-mcp's tests | every route classified; every route a tool or a `no-tool.txt` line |

**Conformance.** `pnpm test:oci-conformance` (`scripts/test-oci-conformance.sh`) runs the
[opencontainers/distribution-spec conformance suite](https://github.com/opencontainers/distribution-spec/tree/main/conformance)
in Docker (its published image, pinned by digest; the image path is
`ghcr.io/opencontainers/distribution-spec/conformance` as far as this design knows: check it when
pinning) against a fresh rolld on port 0 (`--addr-file`), with `OCI_ROOT_URL`,
`OCI_NAMESPACE=conformance/test`, `OCI_CROSSMOUNT_NAMESPACE=conformance/other`, the operator's
token as `OCI_PASSWORD`, `OCI_TEST_PULL=1`, `OCI_TEST_PUSH=1`, `OCI_TEST_CONTENT_DISCOVERY=1`,
`OCI_TEST_CONTENT_MANAGEMENT=1`, `OCI_DELETE_MANIFEST_BEFORE_BLOBS=1`, `OCI_AUTOMATIC_CROSSMOUNT=0`.
It reads the suite's `junit.xml` and compares it with `tests/oci-conformance/expected.txt` (each
test known not to pass, and why), failing on a regression and on an unexpected pass, like
`pnpm test:s3-conformance`. It skips itself when nothing under `crates/oci-proto`,
`crates/packages-control`, the file or the script changed.

## Out of scope in v1, and what later formats reuse

- **Not in v1**: npm, Maven, NuGet, RubyGems, PyPI, Cargo; a pull-through cache of Docker Hub
  (it would fetch what tenants name: it needs `roll_net::PublicOnly` and its own design); packages
  on a project's canvas (a workspace kind `package`, and project-scoped rules); per-package
  collaborators; immutable tags; webhooks for pushes (roll code's delivery queue is the place);
  image signing by roll and vulnerability scanning; `/v2/_catalog`; presigned S3 redirects
  for blob reads (the data host serves them); Fargate pulls; sha512.
- **What a later format reuses** as it is: the owners and permissions (`Owners`, the roll-access
  product `packages` with a `format` in the resource id: `npm:acme/web`), the blob store and its GC
  (content-addressed blobs, links, quarantine, the orphan scan), uploads that stream and verify,
  the visibility and repo links, the trash, metering, the `/v1/packages` shapes (a version's
  `kind`), and the dashboard's pages. What it adds is its own wire protocol beside `/v2` (npm's
  registry JSON and tarballs, Maven's paths) and its own metadata tables, keyed by
  `package_id` like manifests.
