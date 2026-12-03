# Single sign-on on a cluster's data plane

A team's identity provider (IdP) signs people and services in to a cluster's Elasticsearch API
and to Kibana against it. Elasticsearch has three realms for this: `jwt`, `oidc` and `saml`. Each
one is configured in node settings (`xpack.security.authc.realms.<type>.<name>.*`), and
`PUT _security/role_mapping` maps what the IdP says (claims, groups) to roles. OpenSearch Security
has `config.yml` authc domains of the same three kinds. This is the product review's gap 6
(README, "Next").

| Slice | What | State |
| --- | --- | --- |
| 1 | The `jwt` realm and role mappings: services call with an IdP's token | built (this document, "Slice 1 as built") |
| 2 | The `oidc` realm: Kibana's single sign-on | designed below |
| 3 | The `saml` realm | designed below |
| 4 | OpenSearch Security's `jwt`, `openid` and `saml` authc domains | designed below |

## Where a realm is configured

Elasticsearch reads realms from each node's `elasticsearch.yml` and keystore. A roll cluster has
no node of its own, so it keeps its realms **in its own state**, as security objects
(`security.realm`, next to users, roles and role mappings), with Elasticsearch's setting names:

```
PUT _roll/security/realm/{name}      type, order, enabled and the realm's settings
GET _roll/security/realm[/{name}]    secrets read as ::es_redacted::
DELETE _roll/security/realm/{name}
```

The body takes the settings flat (`"claims.principal": "sub"`) or nested
(`"claims": {"principal": "sub"}`), as `elasticsearch.yml` does. A realm of `elasticsearch.yml`
moves over by dropping its `xpack.security.authc.realms.jwt.<name>.` prefix.

We chose this over a control-plane route (`/v1/search/clusters/{id}/realms`) for these reasons:

- Realms are cluster security configuration, like the users, roles and role mappings that roll
  already serves only through the cluster's API. Keeping them together means one place to manage
  them, one audit log (`security_config_change`) and one set of branch rules.
- Living in the cluster's state, realms are persisted, follow the cluster's owner on a fleet, and
  follow its security across point-in-time branches (`adopt_current_security`) for free.
- People reach the API through the console route (`POST /v1/search/clusters/{id}/request`:
  admin and reveal at roll's gate). Tools reach it with the cluster's credentials, and users
  inside the cluster reach it with `manage_security`.

`manage_security` gives no new power: such a user can already make a superuser. The control-plane
route and its catalogue rows come with the dashboard's realm panel ("Next").

## Secrets

`client_authentication.shared_secret` and `hmac_key` (Elasticsearch's secure settings) are sealed
in the state with the deployment's key (`crate::seal`). Each one is bound to the cluster, the realm
and the setting, so it doesn't open in another cluster or in a branch's copy: a branch gets its
realm's secrets again. They are never returned (`::es_redacted::`; sending the marker back keeps
the stored value), and never in an audit entry (`has_client_authentication_shared_secret: true`).

**References** (`roll://ENV/KEY`, roll secrets' `bind_ref`/`resolve_as`) come later. Resolving is
asynchronous and checks the maker again on every use, but authentication runs on every request.
The plan is to resolve at `PUT` through `bind_ref`, keep the value with its digest, and check
`digest_as` on a timer, as snapshot repositories check before each operation.

## How a token is checked

Tokens are checked by `roll_oidc::check`, the verifier roll's workload identities (roll secrets,
roll-access) and accounts' sign-in already use. Slice 1 grew it rather than adding a second one:

- algorithms RS256/384/512, PS256/384/512, ES256/384 and HS256/384/512 (never `none`);
- `KeySet`, a parsed JWKS, and `Keyring`, either public keys or an HMAC secret. The token's
  algorithm picks the keyring, so an HS token never checks against a public key. A key's own
  `alg` binds it, and an HMAC secret shorter than the hash is never used.
- `Policy`: the issuer, a list of audiences (and the claim they're read from), the algorithms,
  the leeway, an optional longest lifetime, and whether `iat` is required.

`Keys::verify` (the workload rules: RS256/ES256, one audience, a day's lifetime) is one policy
over it, unchanged. roll-oidc's `Keys` cache isn't used here: it discovers keys through
`/.well-known/openid-configuration` over a blocking fetcher. A `jwt` realm names its JWKS URL
directly, and a cluster fetches asynchronously through its egress rules. The shared-issuer rule
is roll-oidc's `open_to_others`: a realm whose `allowed_issuer` signs for everyone (GitHub
Actions, GitLab, Google, Entra, Azure DevOps…) must name one of that issuer's tenants in
`allowed_subjects` or `allowed_subject_patterns`, or anyone's token would sign in. It is never
optional. It also knows every spelling of such an issuer: a trailing `/`, and Google's
scheme-less `accounts.google.com`. Its `*` globs are what workload identities write; a realm's
`allowed_subject_patterns` are richer (`?` and `/regex/`, as role mappings read them). So for
a shared issuer the realm refuses a regex pattern outright, and hands the rule each pattern with
every `?` turned into `*`. A tenant written with `?` (`repo:?????/app:*`) is as open as one
written with `*`.

A realm matches `iss` **byte for byte**, as Elasticsearch's `allowed_issuer` does. It takes an
`allowed_issuer` only in OpenID Connect's one form: an `https://` URL with its host in lower
case, and no spaces, query or fragment. A trailing `/` stays, because Auth0's and Entra v1's
`iss` carry one, and exact matching needs it as tokens carry it. Workload identities keep roll-oidc's tolerance of a
trailing `/` (`Policy::exact_issuer` off), because Entra v1 tokens carry one.

### Where keys come from

- `pkc_jwkset_path`: an `https` URL (Elasticsearch also takes a file in its config directory;
  roll takes the file's content as `pkc_jwkset`).
- `pkc_jwkset`: the JWKS itself, at most 256 KiB, holding **public keys only**. A key with
  `kty: oct` or a private member (`k`, `d`, `p`, `q`, `dp`, `dq`, `qi`, `oth`) is refused: the
  document is a plain setting, shown by `GET` and kept in audit entries. Symmetric keys go in the
  sealed `hmac_key`.
- `hmac_key`: sealed, for the HS algorithms.

A URL is a tenant's choice. Only `jwt::prepare` fetches it, before authentication, and
authentication itself never fetches. Each fetch:

- goes through the cluster's egress rules (`crate::egress`, on `roll_net`): public addresses only,
  the node's deny lists, checked on the addresses connected to;
- follows no redirects and uses no proxy;
- stops at 256 KiB and times out after 10 s;
- uses `https`. Plain `http` and private addresses are allowed only by the operator's node
  setting `roll.security.jwt.allow_private`, for local development and tests.

Keys are kept for 10 minutes. A token naming a `kid` the keys lack fetches them again early, but a
realm fetches **at most once per 30 s** whatever arrives. It fetches only for tokens whose `iss`
and algorithm it takes, and one fetch at a time, so a forged token can't make roll fetch per
request. Keys up to a day old keep working while the URL fails.

### What is checked, in Elasticsearch's order

1. The client: `ES-Client-Authentication: SharedSecret <secret>`, compared in constant time.
   `client_authentication.type` defaults to `shared_secret`, as on Elasticsearch, and a realm
   with `none` refuses a request that sends one.
2. The algorithm, against `allowed_signature_algorithms` (default `RS256`).
3. `iss`, exactly.
4. The signature, by `kid`.
5. `exp` and `iat` (both required) and `nbf`, with `allowed_clock_skew` (60 s by default, at most
   5 min).
6. `aud` against `allowed_audiences`. An `access_token` realm reads `fallback_claims.aud` instead
   when `aud` is missing.
7. `allowed_subjects`, `allowed_subject_patterns` (wildcards `*` and `?`, or `/regex/`) and
   `required_claims.<claim>`.
8. The principal claim (`claims.principal`, `sub` by default; `fallback_claims.sub` stands in
   for a missing `sub`).

Tokens over 16 KiB are never parsed. A realm's settings and inline keys are parsed once per
cluster state, so a token costs no parse of them. Nothing is cached but public keys and those
settings: every request verifies its token and maps its roles again, so a role mapping's change
applies to the next request.

A JWT user's access tokens, API keys and background jobs (watches, transforms) keep the realm's
name and type. They never turn into the native user of the same name.

**Background jobs follow the maker's rights now.** A job a JWT user sets up keeps what its roles
were mapped from (groups, DN, the `jwt_claim_*` metadata), even when the user is a superuser. Before
each run, `internal::principal_problem` asks two things again:

- is the realm still there, enabled and a `jwt` realm?
- do the role mappings still give the user every role it had?

If either answer is no, the job stops as it does for a deleted native user. So deleting or
disabling the realm, or changing a mapping, stops what its users left behind.

The token itself can't be checked again, since the job doesn't hold it. An IdP that stops issuing
a service's tokens therefore stops its requests but not its jobs; delete or disable the realm, or
change the mapping, to stop those.

API keys a JWT user made keep working after the realm is gone, as on Elasticsearch: invalidate
them.

**Role mappings stored before rules were checked** never fail open. A mapping whose rules don't
parse, or that holds a pattern that doesn't compile, maps nothing (`mapping::roles` validates
each mapping before it evaluates it), so it can't grant inside `except`.

## Realm order and fallback

| `Authorization` | Goes to |
| --- | --- |
| `Basic` | the file, native and reserved realms (unchanged) |
| `ApiKey` | API keys (unchanged) |
| `Bearer`, shaped like a JWT, with an enabled `jwt` realm | the `jwt` realms by `order` |
| `Bearer`, otherwise | access and service tokens (unchanged) |

The first `jwt` realm to take the token wins. A JWT that parses but no realm takes is refused as
Elasticsearch refuses it: `unable to authenticate user ['aud:…' 'sub:…'] for REST request
[…]`, its claims without the dates. An unsigned token (`alg: none`) never parses, so it goes on
to the token service and is refused there.

On roll's node, a JWT names no cluster, so it works only at the **cluster's own address** (its
host label, `<cluster>.search.example.com`). The node then checks it once the cluster is loaded,
as it checks native users and API keys. A refusal there is the node's usual one, which says
nothing about which clusters have realms. The cluster's IP allowlist applies before any of this.

A JWT user is a user of the cluster's own security: its roles are the cluster's roles. No realm
can make it roll's operator, the cluster's owner (`Verified::ClusterUser` is set only by the
node, for the cluster's own credentials) or another cluster's identity. Its `_authenticate`
answers as Elasticsearch 9.5.5 does: realm `{name, type: jwt}`, and metadata `jwt_claim_<claim>`
for every string, number, boolean or list of them, plus `jwt_token_type`. Audit entries name the
realm as for any other user (`authentication_success` when asked for; refusals as
`anonymous_access_denied`, as other failed Bearer credentials).

## Role mappings

`PUT _security/role_mapping` now checks what Elasticsearch checks:

- `enabled` is required;
- `rules` must parse: `except` only directly inside `all`, and one field per `field`;
- every pattern must compile. A pattern that doesn't is refused when the mapping is stored. It is
  never left to match nothing, because inside `except` that would grant. Role templates
are kept as Elasticsearch keeps them: the template as a JSON string, plus its `format`.

Rules match `username`, `dn`, `groups`, `realm.name` and `metadata.<key>`. A value matches
exactly, by `*`/`?` wildcards, or as a Lucene regular expression written `/…/`; a list matches
when one of its values does. A field the user doesn't have is `null`, so `{"field": {"dn": null}}`
matches a user without a DN. Templates are mustache over the same user (`{{username}}`,
`{{#toJson}}groups{{/toJson}}`), rendered to one role (`string`) or a JSON string or list
(`json`). A template that doesn't render to role names fails the authentication, as on
Elasticsearch. A user that no mapping matches signs in with no roles.

## Slice 1 as built

- `crates/roll-oidc`: algorithms, `KeySet`, `Keyring`, `Policy`, `check`. `Keys::verify` is
  unchanged in behaviour.
- `crates/search-es/src/xpack/security/realms.rs`: the realm API and storage.
- `crates/search-es/src/xpack/security/jwt.rs`: the realm, key fetching, and the user it makes.
- `crates/search-es/src/xpack/security/mapping.rs`: rules and templates.
- `search-server`: a JWT at a cluster's address is that cluster's, and keys are fetched before
  the node checks it.
- Tests:
  - `search-server/tests/http.rs`, `a_jwt_realm_signs_services_in_by_their_identity_providers_tokens`:
    a loopback JWKS server; a mapped role reads; refusals for a wrong `aud`, an expired token,
    `alg: none` and unknown keys; unknown kids don't refetch; a mapping change applies.
  - `search-es/tests/fixtures/xpack/security_jwt.json`: shapes captured from Elasticsearch 9.5.5
    with a `jwt` realm in its config. It covers `_authenticate`, role-mapping shapes and
    validation, templates, a disabled mapping, and the refusals.
  - Unit tests in `roll-oidc` (algorithm confusion, short HMAC keys, times) and `mapping.rs`.

## Slice 2: the `oidc` realm (Kibana)

Kibana's `oidc` provider calls three APIs as its `kibana_system` user:

- `POST _security/oidc/prepare` (realm or issuer, an optional login hint) answers the IdP's
  authorization URL, with `state` and `nonce`.
- `POST _security/oidc/authenticate` (the redirect URL with the code, `state`, `nonce`) answers an
  access and a refresh token.
- `POST _security/oidc/logout` (the token) answers the IdP's end-session URL.

What it needs, mostly built already:

- the realm's settings (`op.issuer`, `op.authorization_endpoint`, `op.token_endpoint`,
  `op.jwkset_path`, `rp.client_id`, `rp.redirect_uri`, `rp.response_type`, `claims.*`) and a
  sealed `rp.client_secret`;
- the code exchange at the token endpoint: the same fetch rules as JWKS, a POST, with no
  redirects;
- the ID token checked by `roll_oidc::check` with the nonce;
- tokens issued by `tokens.rs`. They are already Elasticsearch's access and refresh tokens; their
  user record must keep the realm's name and type, which slice 1 made possible
  (`Principal::realm_name` holds a configured name).

## Slice 3: the `saml` realm

- APIs: `_security/saml/prepare`, `authenticate`, `logout`, `invalidate`, `complete_logout` and
  `metadata/{realm}`.
- Settings: `idp.metadata.path` (a URL fetched like a JWKS, or the document inline),
  `idp.entity_id`, `sp.entity_id`, `sp.acs`, `sp.logout`, `attributes.*`.
- Keys: a sealed SP signing and encryption key pair (`signing.key`, `encryption.key`).
- Signature checks: storage's SAML rules (AGENTS.md, storage: one assertion, a child of the
  response; enveloped-signature then exclusive c14n; references by unique ID; keys only from
  the metadata; no DTDs). `s3-proto`'s `xmldsig` is the code to share, not to copy.

## OpenSearch Security

An OpenSearch-flavor cluster takes `jwt`, `openid` and `saml` authc domains in its security
configuration (`PUT _plugins/_security/api/securityconfig`, `config.dynamic.authc.<domain>`).
A domain's `http_authenticator` has the type and settings: `signing_key`, `jwt_header`,
`subject_key`, `roles_key` for `jwt`; `openid_connect_url` for `openid`. Its users get
**backend roles** from `roles_key`, which `roles_mapping`'s `backend_roles` turn into roles.

The realm API answers 400 on these clusters until then. The `jwt` domain is small on top of
slice 1: the same verifier and key fetching, with the principal an `opensearch::Identity` carrying
backend roles.

## Next

- The dashboard's realm panel and `/v1/search/clusters/{id}/realms` with its catalogue rows
  (read: `read`; changes: `admin`).
- Secrets by reference (above).
- `authorization_realms` (delegated authorization), `claim_patterns.*` and
  `client_authentication.rotation_grace_period`.
- API keys granted with a JWT: `POST _security/api_key/grant` with `grant_type: access_token`, a
  JWT and its `client_authentication`. roll sends a grant's access token only to the token
  service, so a JWT gets "invalid token"; it should go through `jwt::authenticate`.
- Slices 2 to 4.
