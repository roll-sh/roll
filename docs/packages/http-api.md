# roll packages HTTP API

The contract between `crates/packages-control` and its clients: registry clients (Docker, containerd,
Helm, ORAS, crane) on `/v2`, and `apps/dashboard/src/lib/packages-api.ts`, `roll packages`
(`crates/roll-cli/src/packages.rs`) and the MCP tools on `/v1/packages`. Change them together. The
design and its reasons are [README.md](README.md).

- [Registry (`/v2`)](#registry-v2)
- [Control API (`/v1/packages`)](#control-api-v1packages)
- [Shapes](#shapes)
- [Access catalogue](#access-catalogue)
- [MCP](#mcp)

## Registry (`/v2`)

OCI Distribution Specification v1.1, with Docker's token authentication. `<name>` is the full name
`<owner>/<name>` (one to five `/`-separated components in all; README, "Names"). Every response
carries `Docker-Distribution-API-Version: registry/2.0`.

### Errors

Every error body is the spec's:

```json
{ "errors": [{ "code": "MANIFEST_UNKNOWN", "message": "manifest unknown", "detail": { } }] }
```

| Code | Status | When |
| --- | --- | --- |
| `BLOB_UNKNOWN` | 404 | the package doesn't link that digest |
| `BLOB_UPLOAD_INVALID` | 400 | the upload can't continue (a part lost, the blob deleted while linking, too many parts) |
| `BLOB_UPLOAD_UNKNOWN` | 404 | no such upload session for this package (finished, cancelled, expired after 24 h idle) |
| `DIGEST_INVALID` | 400 | a digest that doesn't parse, isn't sha256, or doesn't match the bytes |
| `MANIFEST_BLOB_UNKNOWN` | 400 | a manifest names a config, layer or child manifest the package doesn't have |
| `MANIFEST_INVALID` | 400 | a manifest that doesn't parse or fails a check (README, "Manifests"); an invalid tag, with `detail.tag` |
| `MANIFEST_UNKNOWN` | 404 | no such tag or digest in the package |
| `NAME_INVALID` | 400 | a name that breaks the grammar |
| `NAME_UNKNOWN` | 404 | no such package, or one the caller can't read, or in the trash |
| `SIZE_INVALID` | 400, 413 | a `Content-Length` that disagrees with the body; 413: a manifest over 4 MiB or a blob over the limit |
| `UNAUTHORIZED` | 401 | no caller, or a token expired or without the action (with a challenge) |
| `DENIED` | 403 | a caller who may read but not do this; a deleted package; the spend cap (`detail.code: "spend_cap_reached"`) |
| `UNSUPPORTED` | 405 | deleting a blob a manifest references; `/v2/_catalog` |
| `TOOMANYREQUESTS` | 429 | a rate limit (`Retry-After` in seconds) |

`401` always carries
`WWW-Authenticate: Bearer realm="<ROLL_PACKAGES_URL>/v2/token",service="<host>",scope="repository:<name>:<actions>"`
(no `scope` on `/v2/`), and `error="insufficient_scope"` when a token lacked the action.

### Routes

`Authorization` is `Bearer rlpk_…` from the token endpoint, or a grant token directly
(`Bearer rlt_…`/`rlo_…`, or `Basic` with one as the password), or none (public packages only).
"pull", "push" and "delete" are the action the request needs on `<name>`.

| Route | Needs | Request | Success | Failures |
| --- | --- | --- | --- | --- |
| `GET /v2/` | a valid token, or none | | 200 `{}` with a token; 401 without one (the challenge) | 401 |
| `GET /v2/token?service=&scope=` | Basic, Bearer or none | `scope` repeated (`repository:<name>:pull,push`, `…:delete`, `…:*`) | 200 `TokenAnswer` with the granted subset | 401 `UNAUTHORIZED` (a credential that doesn't resolve), 400 (`service` isn't this host), 429 |
| `POST /v2/token` | form `grant_type=password&username=&password=&scope=&service=&client_id=` | `application/x-www-form-urlencoded`, at most 16 KiB | 200 `TokenAnswer` (`refresh_token` never issued) | as `GET`; `grant_type=refresh_token` 400 `unsupported_grant_type` |
| `HEAD /v2/<name>/manifests/<ref>` | pull | `Accept` ignored (stored media type served) | 200, `Content-Type`, `Content-Length`, `Docker-Content-Digest` | 404 `NAME_UNKNOWN`, `MANIFEST_UNKNOWN` |
| `GET /v2/<name>/manifests/<ref>` | pull | | 200, the exact bytes, as `HEAD` | as `HEAD` |
| `PUT /v2/<name>/manifests/<ref>` | push | the manifest, `Content-Type` its media type, at most 4 MiB | 201, `Location: /v2/<name>/manifests/<digest>`, `Docker-Content-Digest`, `OCI-Subject` when it has a subject | 400 `MANIFEST_INVALID`, `MANIFEST_BLOB_UNKNOWN`, `DIGEST_INVALID` (by digest, bytes differ), `NAME_INVALID`; 413 `SIZE_INVALID`; 403 `DENIED` |
| `DELETE /v2/<name>/manifests/<digest>` | delete | | 202 | 404 `MANIFEST_UNKNOWN`; 403 |
| `DELETE /v2/<name>/manifests/<tag>` | push | | 202 (untagged; the manifest stays) | 404 `MANIFEST_UNKNOWN`; 403 |
| `HEAD /v2/<name>/blobs/<digest>` | pull | | 200, `Content-Length`, `Docker-Content-Digest`, `Content-Type: application/octet-stream`; or 307 to the data host | 404 `BLOB_UNKNOWN`, 400 `DIGEST_INVALID` |
| `GET /v2/<name>/blobs/<digest>` | pull | `Range: bytes=<a>-<b>` (one range) | 200 streamed, or 206 with `Content-Range`; or 307 `Location: <data URL>/v2/<name>/blobs/<digest>?_t=<capability>` | 404 `BLOB_UNKNOWN`; 416 a range outside the blob |
| `DELETE /v2/<name>/blobs/<digest>` | delete | | 202 (unlinked from this package) | 404 `BLOB_UNKNOWN`; 405 `UNSUPPORTED` (a manifest references it) |
| `POST /v2/<name>/blobs/uploads/` | push | no body | 202, `Location: <base>/v2/<name>/blobs/uploads/<upl>[?_t=…]`, `Range: 0-0`, `Docker-Upload-UUID: <upl>` | 400 `NAME_INVALID`; 403 `DENIED` (deleted package, spend cap); 429 (open uploads) |
| `POST /v2/<name>/blobs/uploads/?digest=<d>` | push | the whole blob, `Content-Type: application/octet-stream` | 201, `Location: /v2/<name>/blobs/<d>`, `Docker-Content-Digest` | 400 `DIGEST_INVALID`, `SIZE_INVALID`; 413 |
| `POST /v2/<name>/blobs/uploads/?mount=<d>&from=<other>` | push on `<name>`; read on `<other>` | no body | 201 as above when mounted; otherwise 202 exactly as a plain `POST` (README, "Cross-repository mounts") | as `POST` |
| `PATCH <upload Location>` | push (or the capability) | a chunk; `Content-Range: <start>-<end>` and `Content-Length` (chunked), or neither (streamed) | 202, `Location`, `Range: 0-<offset-1>`, `Docker-Upload-UUID` | 416 (start ≠ the offset; `Range` says the offset); 404 `BLOB_UPLOAD_UNKNOWN`; 400 `SIZE_INVALID` (length disagrees with the body); 413 |
| `PUT <upload Location>&digest=<d>` (`?digest=` without a capability) | push (or the capability) | the last chunk or nothing; `Content-Range` optional | 201, `Location: /v2/<name>/blobs/<d>`, `Docker-Content-Digest` | 400 `DIGEST_INVALID` (the upload ends), `BLOB_UPLOAD_INVALID`; 404 `BLOB_UPLOAD_UNKNOWN`; 416 |
| `GET <upload Location>` | push (or the capability) | | 204, `Location`, `Range: 0-<offset-1>` (`0-0` before any byte), `Docker-Upload-UUID` | 404 `BLOB_UPLOAD_UNKNOWN` |
| `DELETE <upload Location>` | push (or the capability) | | 204 (its parts dropped) | 404 `BLOB_UPLOAD_UNKNOWN` |
| `GET /v2/<name>/tags/list?n=&last=` | pull | `n` 1–1000 (default 1000), `last` a tag | 200 `{ name, tags: string[] }` sorted (byte order), `Link: </v2/<name>/tags/list?n=<n>&last=<tag>>; rel="next"` when there are more | 404 `NAME_UNKNOWN`; 400 `n` out of range |
| `GET /v2/<name>/referrers/<digest>?artifactType=` | pull | | 200 `application/vnd.oci.image.index.v1+json` `{schemaVersion: 2, mediaType, manifests: Descriptor[]}` (each with `artifactType` and `annotations`); empty `manifests` for an unknown subject; `OCI-Filters-Applied: artifactType` when filtered; `Link` names the next page | 404 `NAME_UNKNOWN`; 400 `DIGEST_INVALID` |
| `GET /v2/_catalog` | | | | 405 `UNSUPPORTED` |

- `<ref>` is a tag or a digest. `<base>` is `ROLL_PACKAGES_DATA_URL` when set (an absolute
  `Location` with `?_t=<capability>`), else nothing (a relative `Location`).
- A request carrying `?_t=` is authorized by the capability alone (the upload's or the blob's,
  checked by hash, with its caller re-resolved); `Authorization` is ignored there.
- `TokenAnswer`: `{ token: string, access_token: string /* the same */, expires_in: 300, issued_at: string /* RFC 3339 */ }`.

## Control API (`/v1/packages`)

- JSON bodies and answers. Errors are `{"error": string, "code"?: string}`; codes below. Times are
  unix milliseconds. Ids: `pkg_…`.
- Callers: anonymous (public packages), a signed-in person (their session cookie), a roll code
  owner token (`rlc_…`), a roll token (`rlt_…`/`rlo_…`, decided by roll-access first), the
  operator. "Reader" means may read the package ([README](README.md#who-may-do-what)), "writer"
  may push, "manager" may delete and change settings (the owner's admins; never an agent token).
- `{owner}` is an owner name (an old name answers 308 to the new one, with
  `{"redirect": "<new>"}`). `{name}` is the package's name below the owner as **one
  percent-encoded segment** (`shop/api` → `shop%2Fapi`). `{digest}` is `sha256:<hex>` (the colon
  may be sent as is or as `%3A`). `{tag}` is percent-encoded.
- A private package a caller can't read is a 404, never a 403. A manager-only route answers 403
  to readers and 404 to everyone else.
- Lists page with `?limit=` (1–200, default 50) and `?after=`; a page with more after it answers
  `X-Roll-Next-After: <cursor>`. Page by the header, never by counting rows: rows the caller
  can't read are dropped after the page is cut.

| Code | Status | Meaning |
| --- | --- | --- |
| `invalid` | 400 | a field or parameter that doesn't parse; `error` says which |
| `not_linked` | 409 | `follows_repo: true` on a package with no repo |
| `repo_not_owned` | 409 | the repo is another owner's (a package links only its own owner's repos) |
| `in_trash` | 409 | the package is in the trash: restore it first |
| `not_in_trash` | 409 | restoring a package that isn't deleted |
| `name_taken` | 409 | restoring onto a name that a new package took (can't happen while in the trash; kept for safety) |

| Route | Body | Answer | Who |
| --- | --- | --- | --- |
| `GET /v1/packages` |  | `Info` | anyone |
| `GET /v1/packages/owners/{owner}` |  | `OwnerPackages` (`stored_bytes` only for its managers, else null) | anyone |
| `GET /v1/packages/owners/{owner}/packages?q=&kind=&visibility=&sort=&deleted=&limit=&after=` |  | `PackageSummary[]`, paged. `q`: in the name or description; `kind`: a `PackageKind`; `visibility`: `public` \| `private`; `sort`: `updated` (default) \| `name` \| `pulls`; `deleted=true`: the trash instead (managers only, else 403) | anyone (readable ones) |
| `GET /v1/packages/owners/{owner}/usage?days=` |  | `OwnerUsage` for the last `days` (1–90, default 30) | managers |
| `GET /v1/packages/owners/{owner}/packages/{name}` |  | `Package` | readers |
| `PATCH /v1/packages/owners/{owner}/packages/{name}` | `{ visibility?: "public" \| "private", follows_repo?: boolean, repo?: string \| null /* "<repo>" or "<owner>/<repo>"; null unlinks */, description?: string \| null /* at most 4000; null follows the annotations */ }` | `Package`. Linking needs write on the repo now; another owner's repo is 409 `repo_not_owned`; `follows_repo` without a link 409 `not_linked`; unlinking turns `follows_repo` off and makes the package private | managers |
| `PUT /v1/packages/owners/{owner}/packages/{name}/retention` | `{ untagged_days: number \| null /* 1–3650; null keeps every version */ }` | `Retention` | managers |
| `DELETE /v1/packages/owners/{owner}/packages/{name}` |  | 204: to the trash for 7 days | managers |
| `POST /v1/packages/owners/{owner}/packages/{name}/restore` |  | `Package`; 409 `not_in_trash` | managers |
| `GET /v1/packages/owners/{owner}/packages/{name}/versions?tagged=&kind=&limit=&after=` |  | `Version[]`, newest push first, paged; `tagged=true` only tagged, `false` only untagged; index children and referrers are never versions | readers |
| `GET /v1/packages/owners/{owner}/packages/{name}/versions/{digest}` |  | `VersionDetail` (any manifest of the package, children included) | readers |
| `DELETE /v1/packages/owners/{owner}/packages/{name}/versions/{digest}` |  | 204: the manifest and its tags (README, "Deleting by hand") | managers |
| `GET /v1/packages/owners/{owner}/packages/{name}/tags?limit=&after=` |  | `Tag[]`, by name, paged | readers |
| `DELETE /v1/packages/owners/{owner}/packages/{name}/tags/{tag}` |  | 204: untagged | writers |
| `GET /v1/packages/owners/{owner}/packages/{name}/pulls?days=` |  | `Pulls` for the last `days` (1–365, default 30) | readers |
| `GET /v1/packages/repos/{owner}/{repo}` |  | `PackageSummary[]`: the packages linked to it that the caller can read (at most 100, no paging) | readers of the repo |

## Shapes

TypeScript notation; `?` marks a field that may be absent, `| null` one that is present and null.
`packages-api.ts` names the generic ones apart from its neighbours': `Info` is `PackagesInfo`,
`RepoRef` `PackageRepo`, `Tag` `PackageTag`, `Pulls` `PackagePulls`, `OwnerUsage`
`OwnerPackagesUsage`, `Visibility` `PackageVisibility`.

```ts
type Digest = string;                     // "sha256:<64 hex>"
type PackageKind = "container" | "helm" | "wasm" | "artifact";
type VersionKind = "image" | "index" | "helm" | "wasm" | "signature" | "sbom" | "attestation" | "artifact";
type Visibility = "public" | "private";

interface Identity { kind: "person" | "agent" | "token" | "admin" | "roll"; name: string }
// person: a handle; agent: "agent:<name>"'s name; token: a roll token's name; admin: "admin";
// roll: roll itself (roll apps' pulls never push, so only retention and the trash's purge act as roll).

interface Platform { os: string; architecture: string; variant?: string; os_version?: string }

interface Info {
  host: string;                           // "roll.sh", "localhost:7070": what image names start with
  url: string;                            // ROLL_PACKAGES_URL
  realm: string;                          // "<url>/v2/token"
  data_url: string | null;                // ROLL_PACKAGES_DATA_URL
  limits: { max_blob_bytes: number; max_manifest_bytes: number; trash_days: number };
}

interface OwnerPackages {
  owner: string;
  kind: "user" | "org";
  packages: number;                       // the ones the caller can read, not in the trash
  stored_bytes: number | null;            // managers only
  can_manage: boolean;
}

interface RepoRef { full_name: string; visibility: Visibility }

interface PackageSummary {
  id: string;                             // pkg_…
  owner: string;
  name: string;                           // "api", "shop/web"
  full_name: string;                      // "acme/shop/web"
  image: string;                          // "roll.sh/acme/shop/web"
  kind: PackageKind;
  visibility: Visibility;                 // effective: the repo's when follows_repo
  follows_repo: boolean;
  repo: RepoRef | null;                   // null also when the caller can't read the repo
  description: string | null;
  latest: { tag: string; digest: Digest; pushed_at: number } | null;   // newest tagged version
  tags: number;
  versions: number;
  size_bytes: number;                     // distinct blobs linked
  pulls: number;                          // all time
  pulls_30d: number;
  created_at: number;
  updated_at: number;                     // last push
  deleted_at: number | null;              // only in the trash listing
  purge_at: number | null;
}

interface Package extends PackageSummary {
  visibility_set: Visibility;             // what was set, before following the repo
  description_set: string | null;         // set by hand (null: from annotations)
  retention: Retention;
  pull_command: string;                   // "docker pull roll.sh/acme/api:1.4.0", "helm pull oci://…", "oras pull …"
  platforms: Platform[];                  // the latest version's
  viewer: { can_write: boolean; can_manage: boolean };
}

interface Retention { untagged_days: number | null }

interface Version {
  digest: Digest;
  media_type: string;
  artifact_type: string | null;
  kind: VersionKind;
  tags: string[];
  size_bytes: number;                     // total: manifest, config, layers (an index: its children's, each once)
  platforms: Platform[];
  annotations: Record<string, string>;    // the kept org.opencontainers.image.* keys
  pushed_at: number;
  pushed_by: Identity;
  pulls: number;
  last_pulled_at: number | null;
  referrers: { artifact_type: string; count: number }[];
}

interface Descriptor {
  media_type: string;
  digest: Digest;
  size: number;
  artifact_type?: string;
  platform?: Platform;
  annotations?: Record<string, string>;
}

interface VersionDetail extends Version {
  subject: Digest | null;
  config: Descriptor | null;              // images and artifacts
  layers: Descriptor[];                   // images and artifacts
  manifests: Descriptor[];                // an index's children
  parents: Digest[];                      // indexes in the package that list it
  referrers_list: Descriptor[];           // what refers to it (at most 100)
  pull_command: string;                   // by digest
}

interface Tag { tag: string; digest: Digest; updated_at: number; updated_by: Identity }

interface Pulls { days: { day: string /* YYYY-MM-DD */; pulls: number; bytes: number }[] }

interface OwnerUsage {
  stored_bytes: number;                   // now
  days: { day: string; stored_bytes: number /* the day's average */; egress_bytes: number; internal_bytes: number }[];
}
```

## Access catalogue

Product `packages` in `roll_auth::scope::PRODUCTS`; resources are packages by full name
(`acme/shop/web`). Kind `package` resolves `{owner}` and the decoded `{name}` joined with `/`
(`crates/rolld/src/access.rs`). Rows in `crates/roll-access/src/catalog.rs`:

| Method | Route | Action | Resource |
| --- | --- | --- | --- |
| `GET` | `/v2/token` | read | any grant (`Tgt::AnyGrant`); the endpoint asks `Grant::allows` per scope |
| `POST` | `/v2/token` | read | any grant; as `GET` |
| `*` | `/v2/` (prefix) | by method (`GET`/`HEAD` read, `DELETE` delete, else write) | any grant; the product asks `Grant::allows` for the package the path names with the registry action ([README](README.md#roll-access)). Its methods are listed in `prefix-reviewed.txt` |
| `GET` | `/v1/packages` | read | any grant |
| `GET` | `/v1/packages/owners/{owner}` | read | the product (`Tgt::Product`) |
| `GET` | `/v1/packages/owners/{owner}/packages` | read | a list: `id_field` `full_name` |
| `GET` | `/v1/packages/owners/{owner}/usage` | admin | the product |
| `GET` | `/v1/packages/owners/{owner}/packages/{name}` | read | `package` (`owner`, `name`) |
| `PATCH` | `/v1/packages/owners/{owner}/packages/{name}` | admin | `package` |
| `PUT` | `/v1/packages/owners/{owner}/packages/{name}/retention` | admin | `package` |
| `DELETE` | `/v1/packages/owners/{owner}/packages/{name}` | delete | `package` |
| `POST` | `/v1/packages/owners/{owner}/packages/{name}/restore` | admin | `package` |
| `GET` | `/v1/packages/owners/{owner}/packages/{name}/versions` | read | `package` |
| `GET` | `/v1/packages/owners/{owner}/packages/{name}/versions/{digest}` | read | `package` |
| `DELETE` | `/v1/packages/owners/{owner}/packages/{name}/versions/{digest}` | delete | `package` |
| `GET` | `/v1/packages/owners/{owner}/packages/{name}/tags` | read | `package` |
| `DELETE` | `/v1/packages/owners/{owner}/packages/{name}/tags/{tag}` | write | `package` |
| `GET` | `/v1/packages/owners/{owner}/packages/{name}/pulls` | read | `package` |
| `GET` | `/v1/packages/repos/{owner}/{repo}` | read | a list: `id_field` `full_name` |

No answer field is a credential (`reveals` empty everywhere). `/v2/token`'s answer is a
credential for the registry, but it's only ever what the presented credential could already do,
so it's `read` like the token exchange of a narrower child would be; it never reaches an MCP tool.

rolld's gate (`crates/rolld/src/auth.rs`, `RULES`) gets two rules: `/v1/packages` and `/v2`, both
`Access::Product` ("roll packages: public packages anonymously, sessions, owner tokens, registry
tokens"), like `/v1/code` and `/git`.

## MCP

| Tool | Route |
| --- | --- |
| `packages_owner` | `GET /v1/packages/owners/{owner}` |
| `packages_list` | `GET /v1/packages/owners/{owner}/packages` |
| `packages_get` | `GET /v1/packages/owners/{owner}/packages/{name}` |
| `packages_list_versions` | `GET /v1/packages/owners/{owner}/packages/{name}/versions` |
| `packages_get_version` | `GET /v1/packages/owners/{owner}/packages/{name}/versions/{digest}` |
| `packages_delete_version` | `DELETE /v1/packages/owners/{owner}/packages/{name}/versions/{digest}` |
| `packages_list_tags` | `GET /v1/packages/owners/{owner}/packages/{name}/tags` |
| `packages_untag` | `DELETE /v1/packages/owners/{owner}/packages/{name}/tags/{tag}` |
| `packages_pulls` | `GET /v1/packages/owners/{owner}/packages/{name}/pulls` |
| `packages_set_retention` | `PUT /v1/packages/owners/{owner}/packages/{name}/retention` |
| `packages_restore` | `POST /v1/packages/owners/{owner}/packages/{name}/restore` |
| `packages_for_repo` | `GET /v1/packages/repos/{owner}/{repo}` |

`crates/roll-mcp/src/no-tool.txt`:

```
GET /v1/packages                                                       the CLI's login reads it (the registry's host and realm)
GET /v1/packages/owners/{owner}/usage                                  the dashboard's (billing figures)
PATCH /v1/packages/owners/{owner}/packages/{name}                      a person's call (it can make a package public or link it to a repo)
DELETE /v1/packages/owners/{owner}/packages/{name}                     a person's call (a whole package and every version, into the trash)
GET /v2/token                                                          answers no credential beyond the one presented: Docker's token exchange, a registry token for five minutes of what it may already do
POST /v2/token                                                         (the same)
GET|POST|PUT|PATCH|DELETE /v2/{*rest}                                  the registry's wire protocol (docker, helm, oras), never a tool (a line per method: no-tool.txt matches catalogue rows by method)
```

## Decisions recorded

Settled while building it (each checked against the code, not assumed):

- **(a) A name with `/` in `/v1/packages`.** `{name}` percent-encoded as one segment
  (`shop%2Fapi`) stays one segment: axum's router doesn't decode `%2F`, and roll-access's
  catalogue splits the raw path on `/` before percent-decoding each segment, so a rule's resource
  is `acme/shop/api`.
- **(b) An unknown bearer on `/v2`.** `/v2` and `/v1/packages` are `Access::Product` in rolld's
  gate (`crates/rolld/src/auth.rs`), so a bearer the gate doesn't know (`rlpk_…`, a garbage one)
  passes through and the registry answers its own `401` with the challenge. A grant token
  (`rlt_…`/`rlo_…`) is still decided by roll-access first.
- **(c) The catalogue's prefix row covers `/v2/` itself.** `* /v2/` matches `GET /v2/`
  (`prefix_fits`); the methods it decides under `/v2/{*rest}` are listed in
  `crates/roll-access/src/prefix-reviewed.txt`.
- **(d) Conformance.** `pnpm test:oci-conformance` runs
  `ghcr.io/opencontainers/distribution-spec/conformance:v1.1.1` (pinned by digest in
  `crates/rolld/tests/packages.rs`; linux/amd64 only) against a fresh rolld, with `OCI_ROOT_URL`,
  `OCI_NAMESPACE=conformance/repo`, `OCI_CROSSMOUNT_NAMESPACE=conformance/other`,
  `OCI_USERNAME`/`OCI_PASSWORD` (an org's owner token), `OCI_TEST_PULL`, `OCI_TEST_PUSH`,
  `OCI_TEST_CONTENT_DISCOVERY`, `OCI_TEST_CONTENT_MANAGEMENT` all `1` and `OCI_REPORT_DIR` (its junit
  report is what's compared). All 80 tests pass: `tests/oci-conformance/expected.txt` lists none.
  The suite fetches a token before nearly every request, so its rolld runs with
  `ROLL_PACKAGES_MINT_RATE` raised; registry clients keep theirs and stay far under the default 60
  a minute.
- **(e) An invalid tag** in `PUT /v2/<name>/manifests/<tag>` is `400 MANIFEST_INVALID` with
  `detail.tag` (the spec names no code for it; `TAG_INVALID` is the old Docker registry's).
- **Registry tokens are `rlpk_…`**: roll's checksummed secret format, in roll_auth's
  `SECRET_PREFIXES`, so one found leaked (`roll_access::find_secrets`) is revoked through
  `Access::on_leaked`.
- **`roll packages login`** narrows a roll token to `packages` with `roll token narrow`'s exchange,
  which gives a child an hour at most (`CHILD_MAX_MS`), not 90 days: run it again when it ends. A
  roll code owner token (`rlc_…`) is handed to docker as it is. `--print` prints the registry and
  the password instead of running docker; the user name is `roll` unless `--username` (the token
  decides who the caller is).
- **`roll packages list` names its owner**: no route says whose a token is, so there's no default.
- **Deleting an org** that still has packages (the trash's too) is refused, `409 not_empty`, by
  rolld's `OrgOwners::repos` (`crates/rolld/src/workspace.rs`).
- **`oci.<region>.<domain>`** (`Host::Oci` in `crates/roll-edge/src/hosts.rs`) serves only `/v2`;
  the dashboard's and the API's hosts serve `/v2` too.
