# Permissions: scoped tokens, approvals and audit

roll's control plane takes one kind of delegated credential: a **scoped token**. The user builds it
by choosing products, resources, actions, an expiry and optionally the addresses it may come from.
An agent, a CI job or an MCP client then holds exactly that much power. The same token works on the
HTTP API, through the `roll` CLI and through the [MCP server](mcp.md). Scopes are enforced by the
API, once, in front of every route, so no surface can do more than another.

- Code: `crates/roll-auth` (the scope model, `roll_auth::scope`, and the gate),
  `crates/roll-access` (the store, the catalogue, the evaluator, `/v1/access`, OAuth), wired in by
  `crates/rolld/src/access.rs`. The MCP server is `crates/roll-mcp` ([mcp.md](mcp.md)).
- Client: `apps/dashboard/src/lib/access-api.ts`. Change it and the [HTTP API](#http-api) together.
- Dashboard: `/dashboard/access` ("Connections"), the consent screen at `/oauth/authorize`, and
  `/oauth/device`, where a code a device shows is entered.
  Each connection has a page, `/dashboard/access/tokens/<id>`: how much it may do (full access, ask
  first, read only, or rules of its own), what it did lately, its limits, and under "Details" its
  exact rules, its approvals, and edit and rotate. An agent connects itself from
  `/SKILL.md` (`apps/dashboard/public/SKILL.md`), in one yes, and signs someone new up with a
  code from their mail ([accounts.md](accounts.md#signing-up-from-an-agent)).
- CLI: `roll access …` (one home: [One CLI home](#one-cli-home)), `roll token …` and `roll mcp …`.
- Guides: [access/](access/README.md) (getting started, steps only; this page has the rules).
- Tests: `crates/roll-access/tests/access.rs` (scoped tokens, ask, tokens making tokens, OAuth end
  to end), `crates/roll-mcp/tests/mcp.rs`, and `crates/rolld/tests/auth.rs` (every route a real
  daemon serves is classified, and a full token works where the operator's does).

## What good products do, and what roll takes from them

| product | what's good | what roll takes |
| --- | --- | --- |
| GitHub fine-grained PATs | pick resources (all, or selected repos), then a level per permission (none / read / write); mandatory expiry; an org can require approval | resources first, then a level per product; expiry by default; list results filtered to what the token can see |
| Cloudflare API token builder | policies = permission groups × resources (account, zone, or all); client IP filtering; TTL; templates | rules as permissions × resources; IP allowlist; templates ("presets") |
| Stripe restricted keys | per-resource none / read / write; keys show last used | per-action allow; last used on every token |
| Supabase MCP | `read_only` runs SQL as a read-only Postgres role; `project_ref` pins one project; feature groups | read-only SQL enforced by the database, not by parsing; project pinning; tools listed by what the token can do |
| Neon MCP | branch-based workflows; tools for run SQL, migrations on a branch | branch tools; destructive actions marked as such |
| Vercel / Linear MCP | OAuth 2.1 with dynamic client registration; consent per workspace | the MCP authorization spec end to end, with a consent screen that narrows the grant |
| Tailscale ACL `tests`, AWS IAM Access Analyzer `check-no-new-access` | the policy carries assertions, and CI fails a change that grants too much | a file of expected decisions run through the evaluator (`roll token test`), and the same question in a Terraform plan ("Testing access as code") |
| MCP authorization (2025-06-18, 2025-11-25) | protected resource metadata (RFC 9728), PKCE, resource indicators (RFC 8707), DCR (RFC 7591) | all of it ([mcp.md](mcp.md#authorization)) |

Two things none of them combine and roll does: **ask** (an action that pauses until a person
approves it, the request then running as sent) and one evaluator shared by the API, the CLI and MCP.

## Principals

| credential | prefix | what it is |
| --- | --- | --- |
| operator token | (any) | `ROLL_ADMIN_TOKEN`: everything. The person who runs roll. |
| scoped token | `rlt_` | created by the operator (or a token allowed to manage access) with the builder |
| OAuth access token | `rlo_` | issued to an MCP client after the consent screen; one hour; bound to the client's key when it sent a DPoP proof ("DPoP: tokens bound to a key") |
| exchanged child | `rlt_` | a token's own narrower child for a sub-agent (RFC 8693 token exchange): at most an hour, revoked with its parent ("Narrowing a token for a sub-agent") |
| OAuth refresh token | `rlf_` | rotates on every use; 30 days since its last use; a spent one used again revokes the connection |
| product credentials | `rlc_`, `rla_`, keys… | roll code owner tokens, storage IAM, stream and tasks keys: unchanged, checked by their product |

Each grant secret is its prefix, 34 random characters of lowercase base32 and a 6-character
checksum (CRC-32 of the rest), 44 characters in all. Scanners use the checksum, as GitHub's tokens
carry one, to tell a real roll token from look-alike text without asking roll
(`roll_access::checksum_ok`, `find_secrets`). Secrets made before checksums still work; they just
aren't recognised by scanners.

A scoped token and an OAuth connection are both a **grant**: one row with the rules, expiry, IP
allowlist, name and who made it. An OAuth connection is a grant whose secrets are the rotating
access and refresh tokens. Revoking the grant revokes them all at once. A refresh token, once
used, is kept as spent until it would have expired: presented again later than 30 seconds after
its use, someone else has a copy (OAuth 2.1, section 4.3.1), so the connection is revoked, with why,
and the audit log has it. Within those 30 seconds it's only refused (a client retrying after a lost
answer keeps its connection), and the audit log has that too.
Revoking a refresh token (`POST /v1/access/oauth/revoke`, RFC 7009) revokes its connection, why
"its client revoked it", so a client that signs out leaves nothing listed as live; revoking an
access token ends only that one.

An OAuth connection is **consented** when its person signed the client in themselves: they
allowed it on the consent screen (the authorization-code flow), or approved its device code
(`roll login`). It's written once, when the grant is made, and a refresh, a step-up or a later
assertion never changes it. Nothing else is consented: a scoped token, a session, a workload's
login, a machine client (made for automation, whoever made it), an enterprise app's connection
(the company's identity provider signed it in; nobody was asked), or the operator's own
connection, which is no person's. A product reads it beside the grant
(`roll_auth::Grant::consented`) for what belongs to the person rather than to their rights: roll
secrets' personal values follow it (docs/secrets.md, "Secrets"). Rights never depend on it.
Connections made before roll kept it count as consented unless an enterprise app's sign-in or a
machine client made them.

### Signing the CLI in

`roll login` signs a person's CLI in through the browser, as `gh auth login` and Doppler's,
Infisical's and 1Password's CLIs do, rather than a token pasted into a shell profile:

- It signs in as roll's own public client, `roll-cli` (the server's metadata names it as
  `roll_cli_client_id`; it's built in, never registered, so no registration or metadata document
  can be it), with a loopback redirect on a port it holds (`http://127.0.0.1:<port>/callback`, RFC
  8252: its only redirects, with `[::1]`, on any port; never `localhost`, §8.3) or a device code, and opens the consent screen with PKCE
  (S256), a fresh `state`, and `--scope` (default `developer`) as what it asks for. The screen
  starts from full access when the answer comes back to this computer, and from `developer` with a
  code ([Presets](#presets)). The person chooses what it may do there, as for any MCP client; a person's login waits for
  an admin the same way (`approve_people`). The screen says when the rules reveal without asking.
  Against a roll that names no such client it registers itself as before (RFC 7591).
- The consent screen loads the person's session itself (`GET /v1/accounts/session`, for the CSRF
  token Allow sends): it opens outside the app's shell, from the CLI's or a client's link.
- **The server is the API it was pointed at** (RFC 8414 3.3): its metadata's `issuer` must be the
  CLI's API URL, and the token, registration, revocation and device endpoints must be on that
  origin; otherwise it refuses, saying the address the server gives. So a link that sets
  `ROLL_API_URL=https://evil` can't have a real roll token kept under evil's address and sent
  there afterwards. The issuer is rolld's own address: `ROLL_CODE_PUBLIC_URL`, else
  `http://ROLL_PUBLIC_HOST:<API port>`; point the CLI at that one. OAuth's calls never follow a
  redirect (a 307 would re-send a refresh token).
- The answer's `state` and `iss` (RFC 9207) are checked before the code is exchanged. One whose
  `state` isn't this login's (a stray tab, a page that found the port) is ignored and the login
  keeps waiting; a connection to the port has 5 seconds to send its request line.
- **With no browser here** (`--no-browser`, an SSH session, or a browser that didn't open) it signs in
  with a code instead, as `gh auth login` does (RFC 8628's device flow): it registers as a
  device-only client (no redirect), prints a link and a code (`BCDF-GHJK`: eight letters of RFC
  8628's vowel-free alphabet, about 34 bits), and polls the token endpoint every `interval` (5 s;
  `slow_down` adds 5). The person opens `/oauth/device` signed in, on any device (a phone), enters
  the code or follows the link, and chooses what it may do on the consent screen's own form; a
  person's device waits for an admin as any of their connections does. The page says what asks,
  the network it asked from and when, and that roll never sends anyone a code to enter (device-code
  phishing, RFC 8628 5.4), and warns when it was asked from another network than the browser's.
  The person's mail names the network the device asked from, not only the one the code was
  entered from (a phished victim's own). A request lives ten minutes and is used once; one allowed
  but never collected has its grant revoked when it expires. Only a client registered without a
  redirect may use it (`unauthorized_client` otherwise: a redirect client stays bound to its
  redirect). The user code can't be looked up by a token, and after ten wrong codes in a minute
  every code answers 429 to that caller, a right one too, so guessing gets nowhere and nothing
  tells a hit from a miss. (Many IPv6 /48s could still fill the 10,000 live requests for ten
  minutes: device sign-in waits, nothing leaks.) On a roll
  without the device endpoint, the address the browser ends on is pasted back instead.
- **An agent signing its person up** uses the same device request with `--email`, then `--code` or
  `--wait` ([accounts.md](accounts.md#signing-up-from-an-agent)): each returns, so nothing waits in
  a shell for someone to read their mail.
- `$BROWSER` names the browser to open, as `gh` reads it.
- `roll token whoami` says which credential runs and where it came from (`ROLL_TOKEN`,
  `ROLL_ADMIN_TOKEN`, `ROLL_API_KEY`, or `roll login` and its file), what it may do, and each other
  credential set that loses to it (`gh auth status`); with none, it says to `roll login` and exits 1.
  `--json` adds `credential: {source, unused}`.
- The login is kept in `$XDG_CONFIG_HOME/roll/logins.json` (else `~/.config`), 0600 in a 0700
  directory (written to a fresh file of a random name, never through a symlink, then renamed), one entry per API URL. Commands use it only when no credential is set for the run
  (`ROLL_TOKEN`, `ROLL_IDENTITY`, `ROLL_ADMIN_TOKEN`, `ROLL_API_KEY`, `roll code`'s and `roll
  tasks`' own tokens), refreshing it within a minute of its access token's end under a lock
  (`logins.lock`), so two commands never spend one refresh token. A login that can't be refreshed
  says so once (`run roll login`) and the command goes on without it.
- **Which roll a command goes to**: `--api`, else `ROLL_API_URL`, else the saved login's URL
  (`roll login <url>` signs in to that one). With several logins it's the one last signed in to or
  picked, said on stderr; when none is newest (logins kept before this rule), a terminal asks which
  and remembers it, and anything else is refused with the list. With no login it's a local rolld
  (`http://127.0.0.1:7070`); roll has no hosted default yet. Whichever URL it is, only that URL's
  own login goes with the command: logins are kept and looked up by the URL that issued them.
- **An `ask` the CLI meets** (an `approval_pending` answer, "Approvals" below) is printed at once
  with its approval, the page to approve it on, and a pointer to remembering it (that page's menu
  beside Approve: "For 30 days" or "Always"; below), so later runs in the same
  environment and folder stop asking, then sent again with `X-Roll-Approval` until it
  runs, is denied, or its ten minutes end (then it says how to approve and run it again). A request
  of a scoped or signed-in token still unanswered after 5 seconds says it may be held for a person.
- Logging in again revokes the login it replaces; `roll logout` revokes the connection (its refresh
  token) and forgets it.
- **Its tokens are bound to a key of its own** (DPoP, below): each login makes an ES256 key, kept in
  `logins.json` beside its tokens (the same 0600 file), and roll binds the tokens to it. Every
  request with the login's token goes as `Authorization: DPoP` with a fresh proof (a tunnel or
  shell's WebSocket, and each connection a tunnel carries, too), so a copy of the file's tokens
  without its key opens nothing. git can't send a proof, so `roll preview` pushes with a bearer
  child of the login that ends in 15 minutes (`dpop_bound=false` on the exchange, which itself
  takes a proof by the key). A roll that answers bearer tokens (older) keeps no key.

Grants are made by the operator: the operator's token, or a signed-in admin (docs/accounts.md:
an admin's session acts as the operator). The grant records who made it (`created_by`: the admin's
`usr_…`, "operator" for the token, or the grant that made it), and approvals record who decided
them. A signed-in user who isn't an admin can't manage grants yet: making tokens for their own
repos, agents and projects is the next step, with this same model (their rules can only cover what
they can reach). A grant never uses a session cookie, and a cookie never carries a grant.

Data planes keep their own credentials (Postgres passwords, Redis users, S3 keys, SASL). A scoped
token never opens a data plane. It can be allowed to **reveal** those credentials, which is then
an explicit action of its own.

### DPoP: tokens bound to a key

A client that sends a DPoP proof (RFC 9449; MCP's SEP-1932) with its token request gets tokens
bound to its key: a copy of them, leaked from a log, a config or a proxy, is useless without the
private key. roll's own CLI always does (`roll login`, above).

- **At the token endpoint** (`POST /v1/access/oauth/token`): a `DPoP` header holding a JWT with
  `typ: dpop+jwt`, an `ES256`, `EdDSA` or `RS256` signature (RSA of 2048 bits at least), the public
  key as `jwk` in its header (a private member is refused), `htm: POST`, `htu` the token endpoint,
  an `iat` within a minute of roll's clock and a `jti`. Tokens it makes, of every grant (a code, a
  refresh, a device code, a machine client's, an ID-JAG's, an exchange; not Claude's express
  setup's five-minute token, "Enterprise identity providers"), are bound to the key's
  SHA-256 JWK thumbprint (RFC 7638; RFC 9449's `cnf.jkt`, kept with each token as `jkt`), and the
  answer says `token_type: DPoP`. A refresh token is bound with its access token. A proof that
  doesn't check out is `400 invalid_dpop_proof`; two `DPoP` headers are too.
- **On every route** (rolld's gate, `/v1/mcp` included; `roll_access::evaluate`): a bound token
  works only as `Authorization: DPoP <token>` with a `DPoP` proof by that key whose `htm` and `htu`
  are this request's (`htu` is roll's public API URL and the path, `ROLL_CODE_PUBLIC_URL` or
  `http://ROLL_PUBLIC_HOST:<port>`, the issuer; its query isn't compared), whose `ath` is the
  token's SHA-256, whose `iat` is within a minute either way, and whose `jti` this node hasn't seen
  for this token. Otherwise it's `401` with `WWW-Authenticate: DPoP error="invalid_dpop_proof",
  algs="ES256 EdDSA RS256"`; a bound token sent as `Bearer` (or git's `Basic`) is `401` with
  `DPoP error="invalid_token"`, and an unbound one sent as `DPoP` is `401 invalid_token` saying to
  send it as Bearer. The calls roll's MCP server makes for a tool, and a hop another node already
  decided, were checked where the request came in and aren't checked again. roll code's own
  `/v1/code/mcp` takes bearer tokens only (docs/code/mcp.md): a bound connection reaches roll
  code's tools through `/v1/mcp?toolsets=code`.
- **A refresh** with a bound refresh token needs a proof by its key (`invalid_dpop_proof`
  otherwise), checked before anything is spent, so a copy without the key can't burn the
  connection (a spent token used again revokes it, "Principals"). The new pair is bound to the
  same key. An unbound connection refreshed with a proof is bound from then on.
- **Narrowing** a bound token (RFC 8693, "Narrowing a token for a sub-agent") takes a proof by its
  key, and its child is bound to it, unless the request says `dpop_bound=false`: then a bearer
  child, which only the key's holder can ask for (git can't send a proof; `roll preview` pushes so).
- **Metadata**: the authorization server's says `dpop_signing_alg_values_supported`; the protected
  resource's says it too, with `dpop_bound_access_tokens_required: false`.

Decided (2026-12-03, the safest of each; docs/mcp.md has them too):

- **Binding is offered, not required.** A client that sends a proof gets bound tokens; one that
  doesn't gets bearer tokens exactly as before. Why: most MCP clients don't send proofs yet, and
  refusing them would cut them off. A deployment policy that requires DPoP is a later item
  (docs/mcp-next.md).
- **Once bound, always bound.** A bound token never works as a bearer token, its refresh keeps the
  binding, and nothing turns it back. Why: a fallback is exactly what a thief with a copy would use.
  (A bearer child for git is a new token, asked for with the key.)
- **The replay cache is per node and per family** (`jti`s per token, each kept until its proof
  would be stale anyway: a minute after its `iat`). At most 5,000 a token and 20,000 a family (a
  token and the tokens exchanged from it: one tenant's sub-agents share one share), refused past
  either. A proof is remembered only after the grant's own request limit counted its request, so a
  flood is its grant's to pay first. 200,000 in all is the node's backstop: full, it forgets the
  largest family's oldest proofs (the one flooding) rather than refusing anyone, so one tenant's
  flood never stops another's valid proof. Accepted risk: a proof replayed to another node inside its minute is
  taken there once. It's narrow (seconds, the same method and URL, the proof taken off the wire
  with its token), and the token is still bound to the key: nothing new can be signed. The token
  endpoint keeps no `jti`s: a replay there gets only tokens bound to the same key.
- **Only the algorithms listed** verify a proof: never `none`, never an HS* shared secret.
- **Proofs are checked in the gate before the evaluator** decides anything, and a failure is a
  `401`, never another decision (no audit row, no ask).
- **No server nonces** (`DPoP-Nonce`, optional in RFC 9449 8 and 9). Why: they'd make every client
  retry its first request, and the minute's window with the `jti` cache already bounds a replay;
  a nonce would mainly cover a client whose clock is far off, which a proof refused for its `iat`
  says to check.
- **No `dpop_jkt` at the authorization endpoint** (RFC 9449 10, binding the code): the code is
  PKCE-bound already, and the key is bound when the code is traded.

### Machine clients

Automation with no person (CI, a scheduled agent) uses OAuth client credentials
(`io.modelcontextprotocol/oauth-client-credentials`): it trades a credential at the token
endpoint for an hour's access token, rather than holding a long-lived token in a header.

- **Making one:** the operator, or a person signed in, calls `POST /v1/access/clients {name,
  rules, expires_at?, public_jwk?}`. The rules are exactly a token's, and so is the token policy (maximum life, an
  expiry it must have).
- **What it is:** a confidential OAuth client plus one OAuth grant holding those rules. Each token
  it gets is one more access secret on that grant, so revoking the client
  (`DELETE /v1/access/clients/{id}`) ends them all, and grants are looked up per request as
  always.
- **How it proves itself:**
  - **`private_key_jwt`** (preferred: nothing secret is stored): a JWT signed with the key whose
    public half (`public_jwk`: Ed25519, P-256 or RSA of 2048 bits or more) was registered. It
    needs `iss` = `sub` = the client id, `aud` the token endpoint or the issuer, at most five
    minutes to live, and a `jti` never used before (a replay is refused). A JWK carrying private
    material is refused.
  - **`client_secret_basic` or `client_secret_post`:** a secret roll makes (`rlc_…`, shown once,
    stored as its hash, with a checksum, so a leaked one is found and revokes its client, as a
    leaked token does).
  - **A trusted identity** (trusted publishing, as PyPI's and npm's; AWS's and GCP's workload
    federation): CI's own OIDC token, so nothing is stored or held anywhere.
    - **Making one:** `oidc: {issuer, audience?, subject, claims?, jwks?}` in place of a key or a
      secret. The audience defaults to roll's API. `subject` is the token's `sub` or a pattern with
      `*`. A shared issuer (GitHub Actions, an enterprise's own GitHub issuer, GitLab.com,
      Terraform Cloud, Buildkite, Google, in any spelling whose tokens verify; CircleCI's and
      Bitbucket Pipelines', one per organization or workspace, name one project or repository)
      must name one tenant literally (`repo:acme/web:…`), or anyone's job could sign in, and that rule is never
      optional: it's checked when the identity is saved and again at every sign-in, so one saved
      before the rule knew a spelling stops working until it's saved again. `claims` are up to ten others that must match (`repository_owner_id`, `ref`),
      each a name or a JSON pointer to a nested or list claim (`/realm_access/roles`), with the
      same syntax as roll secrets' workload identities (docs/secrets.md, "Claims").
      `jwks` pins the issuer's keys for one roll can't reach.
    - **Signing in:** RFC 7523's grant,
      `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer&assertion=<the OIDC token>`, with
      `client_id=mcl_…` or without it.
      - **Without a client id** (SEP-1933, Workload Identity Federation: a workload presents its
        platform's token and nothing it was registered with), every live client trusting an
        identity from the token's issuer is checked. Exactly one must trust it. When two or more
        do, it's `invalid_grant` saying to name one, since a shared issuer's token can't say which
        roll client it's for. Past 1,000 clients on one issuer, the request names its client.
      - **The audience:** the identity's `audience`, exactly. For the default (roll's API, which
        is its authorization server's issuer), the token may name the issuer with or without a
        trailing `/`, or the token endpoint, as RFC 7523 §3 allows.
      - **Not refused:** a token presented twice within its lifetime. GitLab's `id_tokens` are one
        token for a whole job, and SEP-1933 leaves replay open (its question 4). The conformance
        suite counts replay as the server's own policy.
      - **Checked:** `a_workload_signs_in_as_sep_1933_profiles_it` (roll-access) holds this to the
        SEP's draft (modelcontextprotocol PR #1933) and to the official conformance suite's
        `auth/wif-jwt-bearer` scenario (conformance #223; a client scenario, so it isn't in
        `pnpm test:mcp-conformance`, which runs server scenarios). The test sends `grant_type`,
        `assertion` and `resource`, the metadata's `grant_types_supported` has the grant, and an
        expired, misaddressed, foreign-key, untrusted-subject or malformed token is `invalid_grant`.
        A missing assertion is `invalid_request` and another `resource` is `invalid_target`.
    - **What's checked:** `crates/roll-oidc`, the same code roll secrets' workload identities use
      (moved there with the secrets thread's review): RS256 or ES256, `iss` exactly, `aud`, `exp`
      and `nbf` with 60 s of leeway, a lifetime of at most a day, then the subject and the claims.
      Keys are fetched only from the issuer named, through rolld's guarded client (public
      addresses, no redirects, bounded reads), cached an hour, and refetched early for a new key
      id at most every 30 s. Sign-ins are capped at 120 a minute per client. A refusal is
      `invalid_grant`, and its text never holds the token.
    - **From the CLI:** `roll token client create ci --product apps --allow read,deploy --github
      acme/web [--ref refs/heads/main | --environment production]` prints the workflow step that
      trades the job's token and exports a masked `ROLL_TOKEN`; `--gitlab group/project [--ref main
      | --environment production]` prints the `.gitlab-ci.yml` lines (`id_tokens` for roll's
      audience). The panel's "GitHub Actions" choice does the same for GitHub. Any other CI:
      `--issuer URL --subject PATTERN [--claim name=value]… [--audience A] [--jwks file]`
      (Buildkite, CircleCI, Terraform Cloud, a cluster's own with its keys pinned).
- **The request:** `grant_type=client_credentials`; its `resource`, if any, must be roll's API or
  MCP server. `scope=read-only` narrows that token to its rules' reads (no asks either), checked
  wherever the token is looked up; no scope (or `granted`) is the client's rules, and any other
  scope is `invalid_scope`: never wider. The answer has no refresh token: the client trades its credential again for the
  next one. Every failure to authenticate is the same `invalid_client`, so an unknown client and a
  wrong credential look alike. A client gets at most 120 tokens a minute per node, counted once its
  credential checks out, so junk naming it can't lock it out and a leaked credential can't mint
  without end.
- **The metadata** lists `client_secret_basic`, `client_secret_post` and `private_key_jwt`, the
  signature algorithms (`EdDSA`, `ES256`, `RS256`) and the grant type.
- **In the audit log** (source `access`, on the client's grant): `create_client`, `rotate_client`,
  `revoke_client` with who did it, and a `sign_in` row for every token a client gets. That row
  holds the client, the kind of credential (`secret`, `key`, or `oidc` with the CI token's issuer
  and subject, such as `repo:acme/web:ref:refs/heads/main`, and `run`, the few claims that say
  which run it was: `roll_oidc::run_claims`, as roll secrets' logins keep), whether it was
  read-only, and the address it came from. It never holds a secret or a token.
- **Runs from a pull request, in the base repository:** a GitHub token from a
  `pull_request_target` or `workflow_run` run (the base repo's workflow, with the base branch's
  `sub`, started by anyone's pull request) signs in only when the trusted identity's claims name
  `event_name` (`--claim event_name=pull_request_target`, or `=*`). Otherwise it's refused, saying
  so. The rule is `roll_oidc::admits`, the one roll secrets' identities, roll apps and roll
  previews use (docs/secrets.md, "Runs from a pull request, in the base repository").
- **In the checkup:** a client that signs in with a secret is `secret_client`, with the fix to
  rotate to a key or to CI's own identity, as GitHub nudges secrets toward OIDC. One whose CI
  identity the shared-issuer rule refuses now (an issuer that became shared, CircleCI's or
  Bitbucket Pipelines', since 2026-12-04, with a subject that names no one project or repository)
  is `refused_identity`: its next sign-in fails. It's decided by `roll_oidc`'s
  `check_identity`, the same call a sign-in makes, and fixed by rotating to a narrower identity.
  Decided 2026-12-04 (safest): refused at sign-in and reported, never grandfathered. Its sign-ins count
  as use, so one that only holds its token for later steps isn't `unused`.
- **Rotating one:** `POST /v1/access/clients/{id}/rotate {public_jwk? | oidc?, keep_old_for_s?}` (or
  `roll token client rotate <id> [--public-key f | --github owner/repo … | --gitlab … |
  --issuer …] [--keep-old 1h]`, which moves a client on a secret to CI's own identity, the
  checkup's fix) gives it a new key, or a new
  secret shown once, keeping its id and rules. The old credential stops at once, and so do the
  tokens it got, unless `keep_old_for_s` (at most a week) keeps it working while the automation
  moves over. What those tokens hold open (live events, a followed CI log; "What's open asks
  again") ends with them, within about a minute, or when that while is over (in roll apps, an hour
  after it was opened). A leaked old secret still revokes the client while it works.
- **From the CLI:** `roll token client create <name> [rules] [--public-key ci.pub.pem]` (rules
  as `roll token create` takes them; the key an openssl PEM, Ed25519 or P-256, or a JWK; without
  one, roll makes a secret and shows it once), `roll token client list` and
  `roll token client revoke <id>`.
- **Who:** the operator makes, lists and revokes every machine client. A person signed in makes,
  lists and revokes their own, which act as them, as their tokens do:
  - within their account's reach;
  - past the policy's `approve_people`, only once an admin approves (no token until then);
  - stopping when they can't sign in.

  They're mailed when one is added. A token never reaches these routes, so a credential can't
  mint another kind of credential.
- **Tests:** `roll-access/tests/access.rs::a_machine_client_trades_its_credential_for_a_token_its_rules_bound`
  (secret and key, rules bounding the token, a replayed assertion, a leaked secret, a revoked
  client); `a_persons_token_acts_as_them`; `a_ci_job_signs_in_with_its_own_oidc_token`
  (the right repository and branch sign in, within the rules; another repository, branch, audience,
  key or an expired token is `invalid_grant`; a shared issuer's wildcard tenant is refused); `roll-cli/tests/token.rs::a_machine_client_from_the_cli_trades_its_secret_for_a_token_held_to_its_rules`.

### Enterprise identity providers

A company's identity provider can decide which of its people may use an app with roll, as MCP's
enterprise-managed authorization (SEP-990) and the IETF's Identity Assertion JWT Authorization
Grant ("ID-JAG", Okta's Cross App Access) describe: the app trades the provider's assertion for a
roll token acting as that person, with no consent screen and no roll sign-in.

- **Trusting a provider** (the operator): `PUT /v1/access/enterprise/idps {idps: [{issuer, jwks?,
  matching?, domains?, admins?, name?, tenant?, sso?}]}` (`roll token enterprise trust <issuer> …`). `issuer` is an
  `https` URL; its keys are fetched from its metadata through the guarded client, or pinned
  (`jwks`). `matching` says how a person is found: `email` (the default: the assertion's `email`,
  with `email_verified: true`, in one of the provider's `domains`, which email matching requires,
  ASCII only, is their roll account's) or `aud_sub` (the assertion names the roll account,
  `usr_…`). A provider names people of its own company, never anyone's: some let people set their
  own email, so an unverified one or another domain is `access_denied`. roll's admins act as the
  operator, past roll's own second factor: a provider signs them in only with `admins: true`.
  The same provider as people's single sign-on is set up once: `sso` names its SSO connection
  (docs/accounts.md, "SSO"; `--sso`, or the form's "same provider" choice), whose issuer it must
  be, and then it vouches for the domains that connection's DNS records proved, read at each
  sign-in instead of `domains` (a domain whose proof is gone, or a removed connection, trusts
  nobody).
  A multi-tenant issuer (one issuer URL many companies share) names the person's tenant in each
  assertion: roll trusts the issuer with one `tenant` (`--tenant`), and refuses that issuer's other
  tenants, and any assertion naming a tenant from a provider trusted without one (anyone can be a
  tenant there, and set up an address in your domain). An assertion has exactly one audience
  (roll's issuer, a string or an array of one), and the token is held to its `resource`: roll's
  MCP server alone makes a token for that server only (refused on the API directly); roll's API,
  both, or none makes an API token. roll's metadata advertises the ID-JAG grant profile
  (`authorization_grant_profiles_supported`, `id_jag_signing_alg_values_supported`: RS256, ES256),
  never which providers it trusts.
- **Registering an app** (the operator): `POST /v1/access/enterprise/apps {name, rules,
  public_jwk?}` answers its `client_id` (`ent_…`, what the provider puts in an assertion) and, with
  no key, a `client_secret` shown once. `rules` is the most the app may do for a person.
  `GET /v1/access/enterprise` lists both (never a secret) with roll's `audience` (what a provider
  puts in `aud`) and `token_endpoint`; `DELETE …/apps/{id}` removes an app and revokes every
  person's connection to it. `PATCH …/apps/{id} {name?, rules?}` changes an app; its people's
  connections take new rules in the same write, so narrowing it narrows every live token at once.
  `POST …/apps/{id}/rotate {public_jwk?, keep_old_for_s?}` gives it a new key, or a new secret
  answered once, keeping its client id and its people's connections; the old secret works up to a
  week longer while the provider moves over, or stops now with every token its people hold and what
  those hold open.
- **Claude's auto-connect** (Claude's connector docs, "Enterprise Managed Auth"). Claude signs the identity assertion itself, under an issuer URL of the customer's Claude organization, and presents its Client ID Metadata Document as the client. Set-up and sign-in:
  - **Register Claude as an app** by its documents: `POST …/apps {name, rules, metadata: ["https://claude.ai/oauth/mcp-oauth-client-metadata", "…/confidential_client"], issuers?}` (`roll token enterprise app create Claude --claude`, or the form's "Claude's auto-connect"). It keeps an `ent_…` id of roll's, and roll makes no secret. Its people's connections are kept under that id: the documents' URL is also the client of people's own Claude connections (roll's consent screen), and those stay theirs, never touched by the app's rules or its removal.
  - **Who may vouch for it:** Claude's own issuer, and the trusted providers it names in `issuers` (`--issuer`, for an identity provider that runs Claude's auto-connect, "IdP-managed"). A provider trusted for other apps signs no one in to it.
  - **How the client authenticates** depends on the document it presents:
    - The public one (`token_endpoint_auth_method: none`) signs in with no credential of its own. The assertion is the credential, so it must be issued now (`iat`) and live at most five minutes; Claude's live a minute, and each is used once.
    - The confidential one, which roll's metadata invites because it lists `private_key_jwt`, signs a client assertion with the keys at its document's `jwks_uri`. That client's id without its assertion is refused.
    - A document naming any other method, or none, is refused.
  - **Caching:** documents and keys are read through the guarded client and kept five minutes, read again for a key id roll doesn't hold, and kept up to an hour through a failed read. They're a client's public claims, never a person's grant.
  - **Rotation:** roll holds no credential of such an app, so there's nothing to rotate.
  - **Trust the organization's issuer:** `https://identity.anthropic.com/issuers/<id>`, exactly as Claude's auto-connect setup shows it (anything else at that host is refused), as a provider with email matching and the domains its people use. Its keys are fetched, never pasted. Claude's issuer then vouches for its members' account emails, which it sends without `email_verified`. Any other issuer (a look-alike, or Claude's with pasted keys) still needs `email_verified: true`, and the domains bound both.
  - **The resource:** when the assertion names none, the token request's own `resource` holds the token. Claude names roll's MCP server, so its tokens are that server's only.
  - **Express admin setup** (`ema_issuer:manage`, advertised in `scopes_supported`): Claude registers its issuer itself, so the admin doesn't copy it.
    - **Who and where:** only for Claude's client (its public document or `/confidential_client`), returning only to `https://claude.ai/api/mcp/auth_callback`, and approved only by roll's admins.
    - **The consent screen** names what approving turns on and asks for the email domains Claude's issuer vouches for, plus the most Claude may do for a person (the app's rules).
    - **The code** (with RFC 9207's `iss` in the redirect, as every roll redirect has) trades for a five-minute, single-use token, with `ema_setup_endpoint` and no refresh token. The confidential client signs a client assertion with its document's keys there.
    - **`PUT /v1/access/enterprise/ema-setup {ema_issuer}`** takes that token, in front of the gate (the token is the credential). In one write it:
      - spends the token;
      - trusts the issuer, a Claude issuer only, for those domains with email matching;
      - replaces what an earlier express setup trusted, keeping a provider the operator set up by hand;
      - gives Claude's app the consent's rules: it registers the app, or narrows or widens an existing one along with its people's connections, as an edit of the app does.
    - **Refusals** are `{error, error_description}`:
      - `invalid_token` for a spent or old token;
      - `invalid_request` for an issuer that isn't Claude's;
      - `access_denied` when the admin who approved isn't one any more;
      - 409 when there are already too many providers or apps;
      - a generic 500 otherwise.
    - **Also refused:** at consent, a mail service anyone can sign up at (gmail.com and the like) as a domain; and roll's client allow-list (`oauth_clients`) without Claude on it.
    - **Audited** as `express_setup`, with who approved (`by`).
- **A leaked app secret** (an `rlc_` with its checksum, found by roll code's push scan or reported
  by GitHub's secret scanning) is revoked like any other: roll drops the secret, the one kept from
  before a rotation, and every token the app's people hold, in one write, and audits it. What those
  tokens hold open ends within about a minute. The
  connections stay; the app signs in again once the operator rotates it (`leaked` in the listing
  says where it was found; a leaked secret is never kept through that rotation).
- The access overview's "Enterprise sign-in" panel does all of this, and `roll token enterprise`
  (`trust`, `untrust`, `app create|update|rotate|remove`).
- **Signing in:** `POST /v1/access/oauth/token` with `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer`,
  `assertion=<ID-JAG>` (header `typ: oauth-id-jag+jwt`) and the app's own authentication
  (`client_secret_basic`, `client_secret_post` or `private_key_jwt`); an assertion alone is
  `invalid_client`. roll checks it was signed by a trusted issuer, `aud` is roll (its API URL),
  `client_id` is the app that authenticated, it hasn't expired, its `jti` is new, and its
  `resource` (if any) is roll's API or MCP server; anything else is `invalid_grant`. A person with
  no live roll account is `access_denied`.
- **What it gets:** the person's own connection to the app (an OAuth grant, made the first time:
  the app's rules, acting as the person, so never past what their account reaches; waiting for an
  admin when roll's people policy says so, `access_denied` until then) and an hour's access token
  on it. A connection revoked or denied in roll stays so (the provider can't hand it back); one that
  lapsed (expired, or idle past roll's policy) is replaced. It's never a consented connection
  ("Principals"): the person wasn't asked, so it reads no personal value of theirs. An app named
  by its documents (Claude) has the client id a person may also have signed in themselves; that
  connection stays theirs: a provider's sign-in gets a connection of its own, never a token on
  that one, and a change to the app's rules leaves it as the person allowed it. No refresh token: the app asks the provider again. `scope: read-only` in the assertion
  narrows the token to reads. Each sign-in is a `sign_in` row in the audit log with the provider
  and the person's subject there.
- Revoking the person's connection ends its tokens and keeps them out of that app; removing the
  app ends all of them (in the same write that removes it); un-trusting the provider stops new
  ones. A used assertion's `jti` is kept past the verifier's clock leeway, so it never works twice.

### When a token is refused

A refused request's answer says what it needed (`needs: {product, action, resource}`) and where a
person can allow it: `widen`, the token's own page with that one rule proposed
(`/dashboard/access/tokens/{id}?add=postgres:delete&id=prj_a`). MCP's refusal text carries the
link, so the agent can hand it to the person. The page shows the rule and asks: "Allow", "Ask me
each time" or "Not now". Nothing widens until they choose, the edit is theirs (the same route as
any change to the token, audited as one), and a link never proposes a wildcard product. A workload's
token, which is fixed, gets no link.

## The grant

```ts
type Grant = {
  id: string;            // tok_…
  name: string;          // "ci", "cursor on my laptop"
  kind: "token" | "oauth";
  rules: Rule[];         // at least one; nothing else is allowed
  expires_at: number | null; // unix ms; the builder defaults to 30 days
  // every answer to a token that expires carries Roll-Token-Expiration (RFC 3339, as GitHub's header); the CLI warns a week ahead
  not_before?: number | null; // unix ms: it works only from then on (Cloudflare's TTL start); before, 401 not_yet_valid saying when
  ip_allow: string[];    // CIDRs; empty: any address
  created_by: string;    // "operator", or the grant that made it ("tok_…")
  created_at: number;
  last_used_at: number | null;
  last_used_ip: string | null;
  revoked_at: number | null;
  client?: { id: string; name: string; uri?: string }; // OAuth only
  rate_per_minute?: number; // 1–100,000 requests a minute across the fleet (each node a share); absent: no limit
  sponsor?: string;      // usr_…: who answers for a grant no person owns ("Sponsors, suspending and access reviews")
  suspended?: { at: number; why: "admin" | "person" | "org_admin" | "review_missed" | "sponsor_offboarded"; by: string; note?: string }; // refused with 401 suspended
  reviewed_at?: number;  // its sponsor's last confirmation: an access review's clock
};

type Rule = {
  product: Product | "*";
  resources: "*" | Selector[];      // "*": every resource, including ones made later
  environments?: string[];          // only resources in these environments
  paths?: string[];                 // only resources under these paths (secrets' folders)
  keys?: string[];                  // secrets only: only these keys of those folders (exact names)
  hours?: Hours;                    // only during this window ("Time windows")
  within?: string;                  // mcp only: only calls whose arguments meet the tool's constraint set of this name
  actions: Partial<Record<Action, "allow" | "ask">>;
};

type Hours = {
  days?: ("mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun")[]; // every day when left out
  from: string;                     // "09:00"
  to: string;                       // "18:00", not included; before from: the window crosses midnight
  tz: string;                       // an IANA zone: "Europe/Berlin", "UTC"
};

type Selector =
  | { project: string }             // a workspace project: every resource in it, as it is now
  | { id: string; index?: string }; // one resource, by its product's id; search, secrets and mcp: only some indices, encryption keys and CAs (`ca:<id>`) or tools; workspace: only the project's `canvas`, where its cards stand
// A selector has exactly these fields: any other is refused, never dropped.

type Product = "workspace" | "postgres" | "redis" | "storage" | "streams" | "nosql" | "queues"
  | "tasks" | "code" | "agents" | "secrets" | "apps" | "previews" | "search" | "observability"
  | "access" | "mcp" | "sqlite" | "mysql";
type Action = "read" | "write" | "delete" | "reveal" | "deploy" | "admin" | "scan";
```

### Actions

Every route is exactly one action on one product. Actions don't imply each other: `write` doesn't
include `read`, and nothing includes `delete`, `reveal`, `deploy`, `admin` or `scan`. The builder fills in
the usual combinations, so this stays explicit without being tedious.

| action | means | examples |
| --- | --- | --- |
| `read` | see metadata and data | list projects, read a file, `SELECT` in a read-only transaction, peek messages, search, read logs and metrics |
| `write` | create and change | create a branch, run SQL that writes, set a Redis key, upload an object, publish, open a change |
| `delete` | destroy or make irreversible | drop a database or branch, delete a bucket or object, purge a queue, delete a topic, restore over a branch, delete a secret or a service |
| `reveal` | see a credential or a secret value | connection strings with passwords, API keys, storage access keys, secret values |
| `deploy` | change production | land a change on a default branch, deploy, roll back or promote to production, bypass a merge queue |
| `admin` | manage access and settings | IAM users and policies, API keys, stream ACLs, owner settings, webhooks, tokens (product `access`), a new password or new keys that cut the clients holding the old ones (Postgres' app role, Redis, NoSQL, search's admin password and a browser key's secret, a queue user that exists, storage's API keys, tasks' signing keys: the answer is the new one, so the product asks `reveal` too) |
| `scan` | ask whether text holds a stored value, never see one | roll secrets' `POST …/scan` (a git server's pre-receive hook, docs/secrets.md): whole candidates of 16 characters or more only |

A call of an upstream MCP server's tool through roll's gateway
(`POST /v1/mcp/upstreams/{id}/tools/{tool}/call`) is classified from the tool's pin, never from
what the request or the upstream says: `read` when its annotations said `readOnlyHint: true` at
its last review, `delete` when they said `destructiveHint: true`, else `write`
([mcp.md](mcp.md#what-a-call-is)). The operator can hold a pinned tool at a stricter action than
that (`read`, then `write`, then `delete`), never a looser one, for an upstream that left a hint
off ([mcp.md](mcp.md#curating)): the call is then the stricter of the two, everywhere an action
is read. A tool that isn't pinned can't be called, and neither can one the operator hid. Curating
a pinned tool's listed name, description or hidden never changes its action, and a rule names the
tool by the upstream's own name, whatever it's listed as.

A route whose effect depends on its body is classified from the body. Comments are stripped
first, so they can't hide what runs, and anything that makes or changes credentials or privileges
(`CREATE ROLE`, `GRANT`, `SUPERUSER`, …) is `admin`. The routes are:

- Postgres SQL: `{"read_only": true}` is `read`, and the SQL runs as a role made for that one query
  that reads the app's tables and nothing more (`roll_reader`, below), in a transaction Postgres keeps read-only (on a branch's
  primary; a read replica refuses read-only SQL). The SQL is one statement a call: roll opens
  `BEGIN TRANSACTION READ ONLY` and takes its snapshot first, so `SET TRANSACTION READ WRITE` or
  `BEGIN READ WRITE` can no longer switch it to read-write. Postgres parses the SQL through the
  extended protocol, which refuses a second statement (a 400: read-only SQL runs one statement at
  a time), so a `COMMIT` can't be followed by a transaction of the SQL's own. Then roll always
  rolls back, so a `NOTIFY` (which Postgres allows in a read-only transaction) is never sent. A
  function the database's owner made `SECURITY DEFINER` runs in that transaction too, and its
  writes are refused. roll doesn't parse the SQL itself. Anything else is `write`, and a grant
  that may not `admin` the endpoint runs it as a role made for that one query too: a member of the
  roles that own the database's objects (its `roll_owner`, which takes what the project's superuser
  owns there, and a branch's app role), and nothing else (below). It
  changes rows and schemas, tables the superuser made included, and what it makes stays
  (`roll_owner`'s); it can't make roles, run programs (`COPY … PROGRAM`) or read the server's
  files, however the SQL is written (dynamic SQL in a `DO` block too). The operator's SQL, and a
  grant's that may `admin` the endpoint (the gate's `roll_auth::Capable`, from the row's
  `capable(Admin)`), runs as the superuser on a self-hosted rolld. On a read replica, write SQL from
  such a grant is refused: send it `read_only`.
  - **Read-only SQL reads the app's tables, write SQL as the database's owners, never more**
    (decided 2026-12-18; until then both roles held `pg_read_all_data`, and the reader
    `pg_read_all_stats`). `pg_read_all_data` reads every table, the catalogs too, so a `read`
    grant read credentials it was never given: a subscription's `pg_subscription.subconninfo`
    (the upstream's password), user mappings' options in `pg_user_mapping` (a foreign server's
    password) and `pg_authid`'s verifiers, the superuser's included: a reveal without `reveal`.
    `pg_read_all_stats` reads every session's statement in flight (`pg_stat_activity`, the
    operator's literals included) and every role's in `pg_stat_statements`. Taking catalog
    columns back from `pg_read_all_data` isn't possible: Postgres gives its members `SELECT` on
    every table whatever a column's grants say, and a list of catalogs to keep from it would miss
    the next one. So:
    - **The read-only role** joins `roll_reader` and nothing else (`roles::READER_SQL`):
      `USAGE` on the app's schemas and `SELECT` on the tables, views and sequences the database's
      owners own there, no owner's rights and no predefined role. Each owner's default privileges
      grant `roll_reader` what it makes from then on, and what's there is granted once, where roll
      already sets a database up: a branch's role (`roles::ROLE_SQL`), every write, and a read on
      a database that has no `roll_reader` yet. A read changes no owner and takes no lock of the
      app's. Row-level security filters it as it filters any role that isn't the table's owner
      (an owner, and a writer through it, reads every row unless the table forces it). It can't
      cancel or end the app's sessions. A function the database's owner wrote that read-only SQL
      reaches (by name, through a view, or one shadowing the catalog's by a closer argument
      type, as `public.to_json(integer)` wins over `pg_catalog.to_json(anyelement)` whatever the
      `search_path`) runs with these rights, so the session keeps the database's `search_path`
      (the app's unqualified names resolve). What it doesn't read: a table the superuser still
      owns (made through the superuser's own connection string, until the next write gives it to
      `roll_owner` and grants it), one a role outside the owners owns, and other sessions'
      statements (`postgres_activity` shows them `<insufficient privilege>`; the operator's SQL
      console still sees them).
    - **The writer** joins the roles that own the app's objects (`roles::OWNERS_SQL`), on 16 and
      later their rights and not their name (`SET FALSE`). `OWNERS_SQL` skips a superuser, a role
      that may make roles, databases or replication connections or bypass row security, and a
      member (by any path) of a superuser or of any predefined role but `pg_database_owner`: a
      roll secrets Postgres link's role holds `pg_read_all_data`, and once it ran a migration it
      owns tables. After the grants, roll checks the role holds no predefined role but
      `pg_database_owner` and refuses the SQL (409) if it does; it checks the reader holds nothing
      but `roll_reader`. Before a write, roll's own SQL gives `roll_owner` what the superuser owns
      in the app's schemas (`roles::OWNER_MOVE_SQL`), each `ALTER … OWNER` waiting a second at most
      for the app's locks and ten seconds for all of them: past that the write goes on without
      the moves, so the app's queries never queue behind them.
    - **`postgres_slow_queries`** is `GET /v1/endpoints/{id}/slow-queries`, and
      `postgres_activity` and `postgres_health_checks` are `GET /v1/endpoints/{id}/activity`
      (`read`): roll's own SQL reads `pg_stat_statements` (the extension's own view) and
      `pg_stat_activity`, since a role without `pg_read_all_stats` sees only its own statements
      and sessions (the health checks' open transactions would all read as none). Every session
      is there, with its state, waits and blockers; a statement's text only for the database's
      own roles (its owners, a role that is a member of one or of `roll_reader`, roll's query
      roles, and for slow queries a role dropped since: "a dropped role's query"), never the
      superuser's or another role's, and never one that could hold a password (`password`
      anywhere in it, any case, or a URI's `user:password@`). Where another role's session
      connects from and its application name aren't shown either. Those statements are shown
      as written, so a `read` caller sees the literals in the database's own sessions'
      statements, values from rows its row security hides included: that text is what makes
      the view useful, and it's the database's own roles' alone. `text=false` leaves it out.
    - **What Postgres counted, while it sleeps.** With `wake=false` those two routes and
      `GET /v1/endpoints/{id}/advice` (`read`: tables', indexes' and id counters' names, sizes and
      counts, which the dashboard's Advice is judged from) don't wake a compute that sleeps: they
      answer what roll kept as it fell asleep (`branch_insights`, `as_of`), as the schema below. No
      value is kept. `pg_stat_statements` has a utility statement as it was written, and a query
      whose entry it dropped while it ran, so a slow statement's text is kept only when nothing in
      it can be a value (a query whose constants are all `$1`; `insights.rs`, `valueless`), and is
      null otherwise. What a session ran, its address and its application name are never kept.
    - **A database's schema** is `GET /v1/endpoints/{id}/schema` (its tables, their columns and
      sizes; `name=` finds some) and `…/schema/{table}` (one table's columns, indexes and links):
      `read`, roll's own SQL, never a row. With `wake=false` a compute that sleeps isn't woken:
      the answer is what roll kept as it fell asleep (`branch_schemas` in roll Postgres' catalog,
      `as_of` in unix seconds; null in a live one), or a 409 with `code: "asleep"` when nothing
      was kept. A new branch starts with its parent's; a restore or a reset forgets it. Defaults,
      enum words, comments and index definitions can hold a value, so `definitions=true` answers
      them only live and only to a caller who may `reveal` (`definitions_hidden` otherwise), and
      they're never kept.
    - **Row security filters direct reads.** A view runs its query as its owner unless it's
      `security_invoker`, so a view an owner made shows `roll_reader` the rows the owner sees
      (all of them, unless the table forces row security): row security filters what read-only
      SQL reads from a table, not from such a view.

    `crates/pg-control/tests/e2e.rs` (`read_only_and_write_sql_read_no_credentials`) checks it:
    a subscription's and a user mapping's passwords, `pg_authid`'s verifiers and another role's
    statement in `pg_stat_activity`, directly, through an owner's shadowing function and through
    an owner that holds `pg_read_all_data`; no predefined role in either query role; a read that
    can't end the app's session, isn't held up by its lock, and is filtered by row-level security.
    `slow_queries_and_activity_are_the_databases_own_roles` checks the two routes, and
    `what_postgres_counted_is_read_while_its_compute_sleeps` what's kept of them.
  - **A grant that may only read is told how to read** (decided 2026-12-05, gap review 8): SQL sent
    without `read_only` from a grant that may `read` the endpoint but not `write` it is refused
    with what would pass instead: the message names `roll db sql --read-only`, the
    `postgres_query` tool and `"read_only": true`, the answer carries `"retry_with": {"read_only":
    true}`, and it offers no widening to write (no `widen`, `request` or step-up). Nothing switches
    SQL to read-only by itself: `roll db sql` sends `read_only` only with `--read-only`, so SQL
    that was meant to write never quietly runs as a read. Reading stays Postgres's to enforce (the
    read-only role), never the SQL's text. The catalogue row says how a request reads
    (`Row::reads_with`); Postgres SQL is the only such row.

  **On roll's hosted fleet tenants never hold a project's superuser** (decided 2026-12-02): the
  superuser is a shell in the compute container (`COPY … TO PROGRAM`, `pg_read_server_files`), and
  the take-backs below only guard roll's own sessions. There the operator's SQL, an `admin`
  grant's and the dashboard's SQL console run signed in as the endpoint's branch's own role
  (pg-control's `SqlAs::AppOwner`; made on first use if the branch has none, the same role as
  `app_connection_uri`'s), and the answer's `ran_as` names it. It owns the database and the app's
  objects, so tables, migrations and trusted extensions work, but it isn't a superuser and holds
  none of the roles that run programs or read the server's files; it can't `SET ROLE` or `SET
  SESSION AUTHORIZATION` back to the superuser, since it never was one. What only a superuser
  may do fails with Postgres's `42501` and a line saying why. Of that:
  - `pg_stat_statements` (which `postgres_slow_queries` reads) roll makes itself:
    `POST /v1/endpoints/{id}/extensions {"name": "pg_stat_statements"}` (`write`), as its own
    SQL, from a short list of extensions whose scripts were read for what a database's owner
    could plant (`roles::ROLL_MADE_EXTENSIONS`);
  - roles, other untrusted extensions (`dblink`, `postgres_fdw`, `file_fdw`, …), `COPY … PROGRAM`,
    the server's files, `ALTER SYSTEM` and `pg_stat_statements_reset` are refused.

  The proxy refuses the superuser's own login there too (`28000`, naming the branch's role to use
  instead; every `user` in the startup packet is checked), and the API never hands its password
  out: a project's answers say `"tenant_superuser": false`, `POST /v1/projects` returns no
  `password`, and `connection_uri` (a branch's, an endpoint's) names only where the endpoint is,
  with no role or password. Code connects with the branch's `app_connection_uri`
  (`POST /v1/projects/{id}/branches/{branch}/app-role` makes it; `roll db create`, `roll db url`,
  `roll db branch`, `roll db replica` and the dashboard make it and show it). Write-only and read-only grants run as
  above either way. rolld decides it with `ROLL_POSTGRES_TENANT_SUPERUSER`: off by default behind
  the edge (`ROLL_EDGE=1`, roll's hosted fleet), on everywhere else; a self-hosted operator keeps
  the superuser. A person who isn't roll's admin never holds it, on either (docs/members.md,
  "Built-in roles"): with no `Operator` beside their `SignedIn`, an `admin` grant's write SQL runs
  as the branch's own role and their answers carry no superuser login or password
  (`"tenant_superuser": false` for them). `crates/pg-control/tests/e2e.rs`
  (`tenants_hold_the_superuser_only_where_they_may`) checks all three.

  Decided 2026-12-02 with roll apps, and why. A self-hosted operator's SQL editor still fires the
  triggers of the app's own tables, because the operator and the app's owner are the same party
  there. Revised 2026-12-18 for members (docs/members.md): on a project at home in a workspace
  project they aren't, since a project admin holds the owner role and can plant a database
  `search_path`, a view over a function of theirs or an `ENABLE ALWAYS` trigger. A project counts
  when it has a home, sits on any project's canvas or a roll apps service links it, and whenever
  that can't be told (rolld's `workspace::postgres_homed`, given to `Control::set_homed`). There
  the operator's and roll admins' SQL runs as the branch's own role (`SqlAs::AppOwner`), as on
  the hosted fleet, and no opt-in to the superuser is kept; roll's own SQL there (roll secrets'
  role links: issue, renew, revoke) runs in process as `SqlAs::Internal` (`pg-control/tests/e2e.rs`,
  `the_operators_sql_on_a_homed_project_runs_nothing_planted_as_the_superuser`). Event triggers can't be planted: making one needs a superuser, and `roles::TAKE_BACK`
  disables any whose function isn't a superuser's before the editor's SQL runs. On the hosted
  fleet nothing a tenant plants runs as the superuser. Nothing grants a role handed to code
  `pg_create_subscription`: a superuser's subscription writes whatever its source publishes,
  `pg_catalog.pg_authid` included. A subscription roll makes for a tenant is made disabled, on
  18 or later, only when every published table is the app's own and none is a system table, and
  it dials its source only through a relay pinned to one checked public address.

  Dropping objects (tables, indexes, columns, schemas, functions)
  needs `delete` on the endpoint: without it the writer is a member of `roll_no_drop`, and an event
  trigger the superuser owns refuses its drops. Deleting rows is a write. The trigger asks who the
  session's role is, so the superuser itself always drops (`pg_has_role` alone says a superuser
  is a member of every role); a database that holds the trigger's older function gets today's with
  the next write-only query.
  `{"app_role": true}` runs the SQL signed in as the endpoint's branch's own role (its
  `app_connection_uri`'s, on the compute; no session of the superuser's), only for the operator and
  a grant that may `admin` the endpoint (it's less than the superuser, but the role owns its objects
  and can drop them), never with `read_only`, and a 409 for a branch with no role. roll previews
  reads a preview's branch this way, so what the preview's code planted runs with its role's rights.
  `{"bound": {rows, bytes, ms}}` keeps at most `rows` rows and `bytes` bytes of cells of the
  answer (the rest read and let go, so the statements still finish as sent; `cut: true` says
  some were left out) and cancels the SQL past `ms` with Postgres's cancel request, whatever
  `statement_timeout` it sets: roll previews' SQL on a preview's branch sends one.

  **SQL as the superuser runs in a database it doesn't own.** The database's owner is a role
  handed to code: a branch's app role, or `roll_owner`, which every write-only grant's SQL is a
  member of. An owner can set the database's `search_path` (`ALTER DATABASE main SET search_path
  = …`) to a schema of its own and put a function, operator or view there named as one the
  superuser's SQL uses, and an unqualified name then runs the owner's code with the superuser's
  rights. So:
  - Everything roll itself runs as the superuser resolves only the catalog's names
    (`search_path = pg_catalog, pg_temp`, sent at connect, which outranks the database's and the
    role's settings): the admin side of read-only and write-only queries, app roles, decoy roles,
    the settings reset after a restore, and the throwaway server that empties a structure-only
    branch. That server also turns the owner's triggers off while it truncates (and gives each
    its setting back in the same transaction), so none keeps a row or runs as the superuser.
    `crates/pg-control/tests/e2e.rs` (`rolls_own_superuser_sql_runs_nothing_of_the_owners`)
    plants both and checks nothing ran.
  - An event trigger is a superuser's, and its function runs as the superuser whose statement
    fires it, so its function is a superuser's too. roll hands no owner role such a function
    (nor a trigger's function on a table that stays a superuser's), and its own superuser
    sessions fire no event trigger (`event_triggers = off` from Postgres 17; before it they run
    as a replica's). An older roll gave a branch's app role, and the database's `roll_owner`
    (so every write-only grant), every routine in the app's schemas, though, and a role that
    owns an event trigger's function can replace its body: the next DDL as the superuser would
    run it. So before anything runs as the superuser through roll (the
    admin side of every query, the app role's own SQL at a deploy, and a session of roll's own
    ahead of the operator's SQL and an `admin` grant's), for every event trigger whose
    function's owner isn't a superuser, roll:
    - **disables the trigger** (`ALTER EVENT TRIGGER … DISABLE`). Taking the function back
      doesn't undo a body the role already replaced, and roll can't tell that body from the
      operator's own, so a trigger that code could have rewritten doesn't keep running as the
      superuser unread. Before 17 it's also the only way to change the owner without firing a
      trigger set `ENABLE ALWAYS` or `ENABLE REPLICA`;
    - **takes the function back** (`ALTER FUNCTION … OWNER TO` the project's superuser). A role
      that holds its function's row in an open transaction delays this by 5 s at most: the
      trigger stays disabled, and the next SQL through roll takes the function;
    - **says so**: on the trigger's comment (`\dy+`), in rolld's log, and as `notices` in the
      answer of the query that did it (`POST /v1/endpoints/{id}/query`: the SQL editor shows
      them, `roll db sql` prints them; if the SQL fails they follow its error).

    Read the function, then enable the trigger as the notice says (`ALTER EVENT TRIGGER …
    ENABLE`, or `ENABLE ALWAYS` or `ENABLE REPLICA` as it was). A function that's a superuser's
    is left alone, so the trigger stays enabled from then on. roll doesn't turn event triggers
    off for the operator's SQL instead: that would silently stop the operator's own triggers,
    and the setting only exists from 17. A read replica can't change anything, and the one
    event that fires there is `login`: while an enabled `login` trigger's function isn't a
    superuser's, SQL as the superuser on a replica is refused, until any SQL through roll on
    the branch's primary has disabled the trigger. The superuser's own connections (`psql` with
    the project's connection string) don't pass through roll, so nothing runs ahead of them: a
    database from before this is put right by its next deploy or its next query through roll.
    `an_event_triggers_function_is_taken_back_from_the_roles_handed_to_code` replays the attack,
    from a branch's app role and from a writer through `roll_owner`.
  - The same goes for a trigger or a rule on a table a superuser owns: its functions (the
    trigger's own, one in its `WHEN` clause, one in a rule's action) run as whoever's statement
    fires it, so once a role that owns one has replaced its body, the operator's `INSERT` runs
    it as the superuser. roll's own sessions fire neither (they run as a replica's), but the
    operator's SQL keeps them. So in the same places, for every trigger (not an internal one)
    and rule on a superuser's table (partitioned and foreign ones too) that calls a function
    whose owner isn't a superuser, roll disables it (`ALTER TABLE … DISABLE TRIGGER` or
    `DISABLE RULE`), takes the function back, and says so the same way: the trigger's or rule's
    comment, rolld's log and the query's `notices`, with how to enable it as it was (`ALTER TABLE
    … ENABLE TRIGGER …`, or `ENABLE REPLICA`/`ENABLE ALWAYS`). Disabling waits 5 s at most for
    writes in progress on the table; a transaction writing to it for longer fails the SQL, which
    can be sent again. A `SECURITY DEFINER` function is taken back too, and made `SECURITY
    INVOKER`: its owner can drop `SECURITY DEFINER` whenever it likes (`ALTER FUNCTION …
    SECURITY INVOKER`), between roll's look and the operator's statement too, and a superuser's
    `SECURITY DEFINER` function would run the body the role wrote as the superuser for anyone,
    the role included, through a trigger on a table of its own. Triggers and rules on the app's
    own tables are left alone: its role can put any there, and writing to its tables as the
    superuser runs them as any trigger would. A trigger the operator puts on their own table
    that calls the app's function (`EXECUTE FUNCTION set_updated_at()`) is disabled too, since
    the app can rewrite that function: the next deploy gives the table to the app's role, and the
    function with it, and the trigger can be enabled again then.
    `a_triggers_function_on_a_superusers_table_is_taken_back_from_the_roles_handed_to_code`
    replays it, with a rule and a `SECURITY DEFINER` function.
  - Not covered: what can't be disabled. A view's query, `INSTEAD OF` triggers and rules (Postgres
    disables neither on a view), a column's default, a check constraint, an index's expression,
    an operator or an aggregate that calls a role's function all run it as the superuser whose
    statement uses them; taking the function back would stop the next rewrite, not one already
    made. roll no longer hands an owner role a function a trigger or rule (a view's too) calls on a
    relation that stays a superuser's, and a relation the project's superuser made is the app
    role's after the next deploy.
  - An owner can set what every session on the database starts with, the superuser's too:
    `ALTER DATABASE main SET role = <itself>` makes each new session of the superuser's that
    role (`RESET ROLE` goes back to it), under the row-level security it forced on its own
    tables, so roll's SQL as the superuser would run with the owner's rights and skip the rows a
    policy hides (roll previews' masking left a real email in a preview this way). So:
    - Every session roll opens for its own SQL as the superuser starts as it, checked: `role=none`
      and `row_security=off` at connect (`roles::catalog_only`, with the pinned path), then
      `roles::NO_TRIGGERS` first, which runs `SET ROLE NONE` (the session's own user; `RESET
      ROLE` would go back to the database's `role`) and `SET row_security = off`, and refuses
      to go on unless `current_user` is a superuser. With row security off a superuser sees
      every row, and a session that isn't one gets an error, never a filtered answer. rolld's
      SQL through the `/query` route (roll secrets' links) starts with `NO_TRIGGERS` too. A
      database's `session_authorization` never applies: the login's outranks it.
    - In the same places as the take-back above, roll resets the database's settings that change
      who a session runs as or what it sees, on the database and for a superuser in it (`ALTER
      DATABASE … RESET`, `ALTER ROLE … IN DATABASE … RESET`): `role`, `session_authorization`,
      `row_security`, `search_path` and `default_transaction_read_only` (which would make roll's
      own writes fail). Each reset is in the query's `notices` and rolld's log. The operator's
      own settings look the same, so only those names are reset, and the notice says how to keep
      one on a role of your own (`ALTER ROLE … IN DATABASE main SET …`): a role's own settings
      apply to its sessions alone, and roll leaves them. Others (`work_mem`, a timeout) are
      left: a timeout can fail roll's SQL, never run it as anyone else.
    `a_databases_role_setting_never_makes_rolls_superuser_sql_the_owners` sets `role` from a
    branch's app role and from a writer through `roll_owner`, with a policy that hides a row,
    and checks every kind of roll's SQL runs as the superuser and sees it.
  - The operator's own SQL and an `admin` grant's is theirs, so it keeps the database's
    settings, `role` included (a session of roll's own resets the hazardous ones just before
    it), `search_path` (`SELECT * FROM users` has to work) and its triggers. Where the app's role or
    a write-only grant
    could have planted something, qualify what you call (`pg_catalog.format(…)`, `public.users`)
    or start with `SET search_path = pg_catalog, pg_temp`, or send the SQL with a grant that may
    only write: its role isn't worth taking over. A function on a table the app's role owns (a
    trigger's, a default's), or one a view the superuser's SQL reads calls, runs as the superuser
    too, whatever the path.
- Redis commands: commands that only read are `read`; `FLUSHDB`, `FLUSHALL`, `SWAPDB` and scripts
  (`EVAL`, `FCALL`, `FUNCTION`, `SCRIPT`) are `delete`; the server's own, Redis's `@dangerous`
  category (`ACL`, `CONFIG`, `MONITOR` and `SYNC`, which stream everyone's commands and data,
  `CLIENT`, `SLOWLOG`, `BGSAVE`, `CLUSTER`, `RESTORE` and the like), are `admin`; the rest `write`.
- roll sqlite and roll mysql SQL: `read_only: true` is `read` (the database itself refuses to
  write); a statement with the word `DROP` anywhere in it is `delete`, and for MySQL `TRUNCATE`,
  `PREPARE`, `EXECUTE`, `CALL` or a comment it runs (`/*!`) too, and needs `write` beside it; the rest `write`. Making or changing
  MySQL's users and their privileges is `admin` too, which the database asks for itself (SQLite has
  none). A token or user with full access needs `write` beside `reveal` to make.
- NoSQL CQL: `SELECT` is `read`, `DROP` and `TRUNCATE` are `delete`, the rest `write`; making or
  reading its roles is `admin`.
- roll code: creating a repo is `write`, but connecting a GitHub repository (`source: {github}`)
  is `admin` (GitHub installations span tenants, so listing them is admin too). Landing is
  `deploy`; `bypass: true` (over the required reviews, the merge queue and a secret-leak
  blocker) is `admin`.
- Streams: changing a stream's `retention_ms`, or a topic's `retention.*`, `cleanup.policy` or
  `delete.retention.ms`, is `delete` (a shorter retention drops records at once); other settings
  are `write`.
- Agents: adding a machine mints its machine token (`admin`, as approving a login is); sharing a
  thread makes an anonymous link to a copy of it (`reveal`, as other shares are).
- NoSQL settings (`PATCH /v1/nosql/databases/{id}`): changing the masking policy (applied at read
  time for every role, so dropping it shows a reader raw values) or turning `read_only` off is
  `admin`, as roll previews' project settings are; its other settings are `write`.
- Storage IAM: `Get…`, `List…`, `Simulate…` and the credential report are `read`, the rest `admin`.
  A call that answers a credential or sets one its caller knows needs `reveal` too, as
  `POST /v1/storage/keys` does: an access key, a console password, an MFA device's seed, a SAML
  provider's metadata, a signing certificate or an SSH key. So does an action roll doesn't list
  (`roll-access/src/iam_actions.rs`).
- A link to a file in storage (`POST /v1/storage/buckets/{name}/presign`, `…/url`) is `reveal`, and
  `read` on the bucket too, since it hands out what's in the file. One to upload (`method: "PUT"`)
  needs `write` instead of `read`.
- git pushes (`POST /git/{owner}/{repo}/git-receive-pack`): from the ref updates at the start
  of the body (read without buffering the pack). Each update is one action: moving the repo's
  default branch, directly or through `refs/land/<default>` (which lands onto it), is `deploy`;
  deleting a ref `delete`; anything else `write`. A push needs **every** action its updates take
  (actions don't imply each other, so `delete` and `deploy` don't cover a new branch), and the
  approval and the audit log list the updates. A body that can't be read that far, or is
  compressed, needs `write`, `delete` and `deploy`. Fetches are `read`. git sends the token as a Basic password (any user
  name), which the gate takes like a bearer token; roll code's git server then takes the gate's
  word (`code_git::Vouched`) and records the push as `token:<name>`. An `ask` push is bound to its
  ref updates; push again once it's approved (the same push finds its approval), or wait on it with
  `git -c http.extraHeader="X-Roll-Approval: apr_…" push`.
- An apps shell (its WebSocket, and all of a session: opening, keys, screen, resizing, closing) runs
  any command where the service runs, with its variables: `admin` in every environment, as an
  agent's shell is. Waking a sleeping environment starts compute someone pays for: `write`.
- A service's settings (`PATCH …/services/{id}`) are `write` only for how much of it runs and how
  it's watched: its size, scale, health checks, suspend and sleep timers, alerts, rollout,
  restarts, affinity and a job's timeout (`APPS_WRITE_RUN`); `run.rollback_on_crash` is deploy
  (it has roll put an older deployment live by itself). Everything else is `deploy`: `source`
  and `build` (the next landing deploys them), `run.start`, `run.pre_deploy` (it runs with
  production's variables), `run.schedule` and `run.schedules` with their `timezone` and `retries`
  (commands run as jobs of the live deployment: a production job is deploy, so one on a timer
  is), `run.kind`, `run.port`, `run.volume`, `run.public` and `run.tcp` (on the internet or off
  it, at once), and any run key apps adds later until it's listed, so a new setting is never a
  quiet way into production. Rolling back to a deployment puts back the variables it went live with
  (unless `keep_variables`); it's the environment's act as writing its variables is (`deploy` in
  production, `write` elsewhere), and the answer names them without values.
- A route whose product filters its answer per environment and path itself, asking the caller's
  `Grant` for each finding, can be matched by rules limited to some environments or paths too
  (`Row::filters_itself`): a token for staging would get staging's findings, never production's,
  rather than a 403. Secrets' health, leak scan and events feed have it; secrets' cross-project routes
  (`GET /v1/secrets/search`, `GET /v1/secrets/findings`) take any grant and keep each project's
  results only where it may read. An approval on such a route is approved once (a rule from it
  would drop the token's environments).
- Linking another resource to an apps service (`PUT …/services/{id}/links/{kind}/{ref}`, or
  `links` in a new service's body) puts its address and password in the service's variables, where
  the service's code reads them: it also needs `reveal` on each linked resource (a `postgres` link
  on that Postgres project, `redis` on that database, `bucket`, `stream`, `queue`, `nosql`, `sqlite`, `mysql` likewise;
  a kind roll doesn't know is refused). A worker scaled on a stream group's lag (`run.scale.stream`
  in a new service or a `PATCH`) has apps read that stream for it: `read` on it too. So does a roll
  code repo apps reads for the caller: a plan or an import of `repo`, a service built from
  `source: {kind: "repo"}` (made, or changed to it), each needs `read` on that repo, so no apps
  grant reaches a repo's code, head, stack or `roll.toml` by itself. When that decides, the approval is about the linked
  resource, so remembering it allows revealing that one (all of reveal on it, not only the link), and the route's own action on its resource too when that asked as well (the card names both, whichever of them it's about: "One yes for several actions");
  when several linked resources aren't allowed outright, the approval names them all. Each linked resource's reveal is its own audit row.
- A roll secret another product writes or reads once as the caller is lent the same way:
  - **The routes:** search's admin password rotated into one (`POST …/password` with `secret: {environment, path?, project?}`, `write`; the project left out is the one the cluster is on), and roll apps' Cloudflare or DigitalOcean token for writing a domain's records (`POST …/domains/{host}/configure` with `cloudflare_token: "roll://[PROJECT@]ENV[/folder]/KEY"`, or `digitalocean_token` with `provider: "digitalocean"`: `reveal` on its folder, read once with `Secrets::use_once`; the project left out is the service's; `route53` and `clouddns` read no secret).
  - **What's checked:** `write` (or `reveal`) on that folder as roll secrets decides it, protected environments included. The environment and path are checked as roll secrets names them, so a pattern like `prod*` is refused rather than remembered as a wildcard.
  - **An approval** names that folder, even when the route's own action asks too. Remembering it allows that folder and its subfolders in that environment (a folder's rule reaches every folder under it). `/`, the default, is the whole environment, so a secrets approval at the root (or naming no folder) is remembered for 8 hours at most, and the approval screen offers only that. A secret lent to another product's route names its key (apps' DNS token as `roll://production/CF_TOKEN`, search's rotated password's `key`): the rule handed to the product and the one remembering its approval reach that key name only (`keys`), in that folder and the folders under it (a folder's rule reaches them), so a lend at the root is remembered for that key name across the environment, 8 hours at most there, and another key asks again. One naming no key at the root is approved once only (remembered, every later call would reach every key there). Reading the folder to find the secret stays the folder's. The card names the lent key. A folder has one spelling, roll secrets' (`/api/` is `/api`, `roll_secrets_ref::folder` for both): one secrets would refuse (`//`, `/a//b`, `.` or `..`) is refused at the gate before anyone is asked, a rule's `paths` read `/api/` as `/api` and refuse the rest, and anything deciding the whole environment counts `/` spelled with more slashes as the root. A rule stored with `//` before that reaches no folder. The folder is the one the request reads: `?path=` for most routes (a batch's items may each name their own, which roll secrets checks again one by one), the body's `path` for resolving, comparing and importing a `.env` (absent is `/`), a share's `from.path` beside its `from.environment` (the share's environment too, as a path names others'), and an import source's own `path`. An import with `replace` (deleting the folder's keys the file lacks) needs `delete` and `write`. A body the gate decides from must be the JSON object (or, for imports, the array) the route reads: a product parsing into a typed struct would take an array field by field, where the gate reading by name sees nothing.
  - **The grant the product gets** carries one exact rule (that folder: `write` or `reveal`) for this request, plus `read` on that folder whenever the action passes, allowed outright or approved, since the product reads the version back. roll secrets checks the caller again inside, and nothing else in the project opens.
  - **A remembered approval** keeps to what it named. When the route's own action asked too (admin on the cluster), the card names both ("write secrets prj_… in production:/ai, and admin search cl_…"), and remembering keeps both. What the approval covers is recorded when the gate asks (the approval's `also` and `also_more`), never worked out again from the token at approval time, so a later approval never remembers more than it asked. That route's own rule is skipped when the token's rules, temporary ones included, allow it already, and remembering is refused when roll's policy asks again for it. Something new, which has no id yet, is named and never remembered.
  - **A secret a product keeps following needs `reveal` allowed outright.** That covers an inference endpoint keyed by a secret (its sync) and a bound `roll://` reference: either is checked again as its maker at every use, so an approval can't stand in for it.
- **A deploy writes roll secrets as its caller** (roll apps' env store, docs/apps/README.md, "roll
  secrets as the env store"). A deploy or redeploy a token or a person starts moves the
  environment's plain variables into the service's own folder (`/services/<service id>`) as one
  write of theirs. That write isn't lent: the gate decides the route as apps' `deploy` (`write`
  outside production), and roll secrets decides the write inside it with the caller's grant (a
  person's token within their session), which must allow `write` on that folder outright. A rule
  that asks, one that only reads, or none: refused there, never held for an approval. The deploy
  goes on, writes nothing in roll secrets, and its answer's `variables_move` says why (names
  only, never a value); every variable stays roll apps' own and the deploy runs with it. Decided
  2026-12-04 (safest): a refusal, not a lend, since the move is optional (the deploy runs the same
  without it), and an approval of a deploy would otherwise hand over writing the folder too.
  `/v1/access/check` and the what-if name that second write (the route's `also`,
  `Row::writes_too`); it changes no decision. Tested by
  `crates/rolld/tests/secrets.rs::a_deploy_writes_roll_secrets_only_where_its_caller_may`.
- Comparing a local copy with a secrets folder (`POST …/environments/{env}/diff`, by fingerprint,
  names only) tests a guess at a value: `reveal` there, as reading the values is.
- A secrets project's backup (every value, sealed to a key the caller chooses) and restore are
  `admin`, as in secrets itself.
- Secrets' imports (`PUT …/environments/{env}/imports`, `[{project?, environment, path}]`) are a
  copy from each in-project source: `write` on the importing folder plus `reveal` on every folder
  imported. Importing another project's folder is `admin` on the importing folder (that project's
  admin must export it too). Secrets also needs `admin` to change a protected environment's imports.
- An apps deploy hook (`POST`/`DELETE …/environments/{env}/hook`) is a credential that deploys
  outside roll's tokens (its URL is the secret): making, rotating or removing one is `admin`, as an
  API key is.
- Sending a project's data out of roll with a signing secret shown once is `reveal`: an apps
  webhook notification target, and an apps log drain (every service's output, POSTed signed).
- Copying another environment's values is reading them: a row with `copies_from` (apps' `PUT
  …/environments/{env}` and its `variables_from`, secrets' `POST …/environments/{env}/promote` and
  its `?from=`) also needs `reveal` on the same resource in the environment the body or query
  names, and the request gets the weaker of the two decisions. A person's token needs its person's
  session to reveal it there too (docs/members.md), and a bot's turn the token that asked it. When
  the copy decides, the approval
  is about the environment and folder copied from, so remembering it allows exactly that. A query
  parameter the gate decides from (`?path=`, `?from=`) must appear once: a repeated one is
  `400 repeated_parameter`, since the product could read another copy of it.
- A body the gate decides from has to be JSON it can read: one that isn't is `400 bad_request`,
  never decided as an empty one. One with a list where the route reads an object, or another shape
  than it reads there, is refused the same way. Each refusal is one row in the audit log, and
  nobody is asked. This holds for an admin a guardrail applies to, and the dry run
  (`/v1/access/check`) says so too.
- A search cluster created with a `parent` (`POST /v1/search/clusters`) is a branch of that
  cluster, a copy of its indices: it also needs `write` on the parent, as
  `POST /v1/search/clusters/{id}/branches` does there, so a token whose rules name one project
  can't branch a cluster outside it.
- An app preset index (`POST /v1/search/clusters/{id}/indices/{index}/preset`) is `write` on that
  index, though it also makes a cluster-level object Elasticsearch keeps behind
  `manage_search_application`: the search application `<index>-search` and its alias. Its name
  comes from the index, a name already taken is refused, and it reads only that index, so a grant
  on the index reaches nothing it didn't. Changing or deleting the application afterwards goes
  through the console, which is `admin`.
- The search console (`POST /v1/search/clusters/{id}/request`, any method and path as the
  cluster's owner) is `admin` at the gate. The gate decides who may; the cluster's IP allowlist
  then decides from where, as for a request to its endpoint (search asks it itself, for the
  console and every other route that goes on to the cluster's API: no token or permission is
  checked there). A console request that answers or sets a credential
  also needs `reveal` on the cluster, as `POST …/keys` does: search decides it on the API the
  cluster's own router picks for the request (`search_es::routes::handles_credentials`:
  `Api::answers_credentials`, new API keys, service, OAuth2, SAML, OIDC and PKI tokens,
  enrollment, connector and Fleet secrets, connectors' configurations, which Elasticsearch returns
  with their sensitive values; `Api::sets_credentials`, a user's password), and runs it only when
  the gate says the grant may reveal there too (the row's `capable: [reveal]`,
  `roll_auth::Capable`). Anything short of allowed is a 403: the gate asks for approvals before a
  request reaches a product, and it can't know this request needs one without reading the body,
  so a rule that asks for `reveal` isn't asked here (the 403 says so). A token that should do this
  needs `reveal` allowed, or can use `POST …/keys`, which asks as any route does. The gate reads
  no console body.
- A search API key (`POST /v1/search/clusters/{id}/keys`) is what the key may do: `reveal` when
  its `access` is `read`, `write` when it's `append` (it adds documents), `delete` when it's `data` (its role deletes indices and sets
  lifecycle policies), and `admin` when it's `admin` (the default, everything the cluster's own
  user may do, as the console is) or anything else. A new admin password (`POST …/password`) is
  `admin`. Both answer a credential, so search refuses them (403) to a grant that can't also
  reveal on the cluster (`capable: [reveal]`).
- A storage access key (`POST /v1/storage/keys`) and a role's session
  (`POST /v1/storage/roles/{name}/sessions`) are what they may do (`permission`): `reveal` for one
  that only reads, and `write`, `delete` and `admin` too for any other, a session with no
  `permission` of its own (it has the role's) among them. A refusal names all of them, the ones
  the token lacks, and how to ask for one that only reads. The developer API's keys
  (`GET /v1/storage/api`) are `admin` and `reveal`: its service key does everything in the account.
- Agents' machine commands, by `policy::agent_may`'s tiers: diffs and file reads `read`; working
  threads `write`; publishing with `land` `deploy`; a shell, writing files, rolling back, raising a
  thread's runtime or interaction mode, answering an agent's approval, endpoints, the gateway,
  projects, the machine's settings, and any type it doesn't know `admin`.
- Creating a model gateway guest link (`POST /v1/code/agents/{owner}/gateway/links`) requires
  `admin` and `reveal` on that owner's agents. Its one-time token is enough to claim one gateway
  key. The recipient needs no roll account. The key only works at the gateway's public address
  under the limits its manager chose ([Guest links](code/gateway.md#guest-links)).

A public route (`Access::Public` in rolld's `auth.rs`: health, a shared link, OAuth's endpoints)
stays public for a request carrying a grant: it's served as anyone's, with no grant and no
operator marker.

Routes not in the catalogue are the operator's alone. A product that adds a route gets nothing
for scoped tokens until its row exists, and `crates/rolld/tests/auth.rs` fails until every route
rolld serves has a row (or an explicit "operator only").

### Resources

A request's resource is found from its route: a path parameter (`/v1/projects/{id}` is the
Postgres project `id`), or a lookup for ids that don't name their resource (a code change `chg_…`
is in a repo; a Postgres branch is in a project). The evaluator then knows the resource's
**product**, **id**, **workspace project** (from `crates/roll-workspace`, as it is at that moment)
and **environment** where the product says (a secrets environment, an app environment, a preview).

- `"*"` matches every resource of the product.
- `{project}` matches resources in that workspace project at the time of the request. Moving a
  resource out of the project takes it out of the token's reach at once.
- `{id}` matches one resource. A roll code repo is one resource however it's spelled: in any
  case, and with `.git` or without (roll code finds `ACME/Site.git` as `acme/site`), whether the
  request, the rule or a project's canvas spells it so. An owner (product `agents`) and a package
  are one in any case too. Every other product's ids are compared as they are. A refusal, an
  approval and an audit row name the repo as the request did: naming it as roll code has it would
  tell a caller who can't see a private repo that it's there. A name a repo was moved away from
  isn't one of its spellings, and a token does nothing under one: roll code's routes answer 301 to
  a caller who can read the repo where it is now (to roll code, an operator's token can read
  every repo) and 404 to anyone else, and git refuses it (403,
  without saying the new name). So the rules on the name it has now always decide.
- `environments` narrows a rule to resources whose environment the product knows and is in the
  list. A resource without a known environment never matches such a rule. Secrets and apps carry
  the environment in their paths (`…/environments/{env}/…`); previews' resources are in `preview`.
  An entry ending in `*` is a prefix (`staging-*` covers `staging-eu`); `*` alone isn't one (leave
  `environments` out for all of them). A product can say what an environment named in a path is
  (`Resolver::environment`, registered per product in `Resolvers::environments`): a preview's own
  environment (`pv-12`) is `preview`, so "Previews only" reaches it. A rule never names a preview
  by its own name: `preview` stands for all of them.
- A rule no request can meet is refused when it's written ("Rules that match nothing").
- `paths` narrows a rule to resources with a path under one of these (`/api` covers `/api/db`, not
  `/apix`). Secrets' folders come from `?path=` (`/` without it).
- Ids are canonical: a Redis database, NoSQL database or stream named by its name is checked under
  its id, a Postgres endpoint under its project, a Redis replica under its database, and a code
  change, thread or work item under its repo (`owner/name`). tasks' queues, topics, schedules and
  functions are `queue:<name>`, `topic:<name>`, `schedule:<id>` and `function:<id>`, so a rule for
  a queue never matches a topic of the same name. Publishing (a message, a batch, a raw publish, a
  schedule) needs `write` on tasks as a whole, since a message can go to any address, and asks about
  the topic and the queue it names too, so a guardrail on one holds there: a batch naming it is
  refused whole. Pointing an existing schedule at a topic or a queue asks about that one too, so a
  token for the schedule alone needs a rule for it. Names count as they're written, `Orders` isn't `orders`. An upstream MCP server (product `mcp`) named by
  its name is checked under its id (`mcpu_…`): removed and registered again under the same name,
  it's a new resource that no old rule reaches. One registered in a workspace project is in the
  project it's at home in (never one whose canvas it was only dropped on), so a rule on that
  project reaches it: a member's role (`mcp` is a member product: viewer `read`, developer also
  `write`, admin and owner everything), or a token confined to the project. A registration
  naming `project` in its body is decided by that project (`admin` there); one naming none needs
  a rule on every upstream, as before (docs/mcp.md, "In a project").

Moving a resource into or out of a workspace project changes which tokens reach it, so the
workspace's membership routes (`PUT`/`DELETE …/projects/{id}/resources/{kind}/{ref}`) need
`write` on the project **and** `admin`, allowed outright, on the resource where it is now.

Routes that aren't about one resource:

- **Lists** (`GET /v1/projects`) need the action on the product. Unless a rule allows the action
  outright on every resource, the answer is filtered to the items allowed outright: a token for
  one project sees only that project's databases, and items that would only `ask` are left out
  (a list is never held for a person). A person's token on a member product (docs/members.md)
  always has its lists filtered, whatever its rules say: an item stays when its rules and its
  person's session both allow it. So has a bot's turn asked with a token: that token must allow the
  item too.
- **Creates** (`POST /v1/projects`) need the action on the product with `"*"` or a `{project}`
  selector. With a `{project}` selector the request must name the project (`X-Roll-Project:
  prj_…`); the new resource is put in it, in the same request, before the answer returns. A token
  for one project can make databases only in that project.
- **Product-wide** routes (settings, usage of the whole product) need a rule with `"*"`.

### Credentials in answers

Many answers carry credentials besides what they're about: every Postgres project view has
connection strings with the password, Redis and NoSQL views have passwords and tokens, bucket views
have webhook secrets. Such rows name their credential fields, and unless the grant may `reveal` on
that resource, the gate replaces them in the answer before it leaves: a URL keeps everything but its
password (`postgres://roll:redacted@host/main`), anything else becomes `"[redacted]"`. A token that
may create a database without `reveal` gets the new database, not its password. `ask` for `reveal`
counts as not allowed here: an answer is never held for a person. A call that makes a credential
shown only once (roll code's owner tokens, review apps and their rotation, agent machines and
install codes) needs `reveal` itself, before it runs: asked, it waits for a person before anything
is made; refused, nothing is. Decided 2026-12-12 (review 12): redacting a credential shown once
would leave it live and unusable, a token nobody can see but that still works until revoked.

A credential roll makes and answers once (an `rl?_…` token, code or secret) is one too, whatever
action its route is: adding an agents machine (`token`, `rlm_…`) or an install code (`code`,
`rli_…`, one exchange makes a machine and its token), an owner token (`rlc_…`), a review app's
token and secret (made or rotated), a repo webhook's generated secret, an automation's webhook
secret when it's saved, and an apps deploy hook's `path` (`rlk_…`). Without `reveal` an `admin`
grant does the work and gets the credential as `"[redacted]"`. So do storage's app settings
(`PUT /v1/storage/api/auth`), whose answer holds the app keys. Asking for the CDN Worker's keys
(`GET /v1/storage/cdn/worker?secrets=true`) is refused without `reveal`. Decided 2026-12-12, after a grant
with agents `admin` and `reveal` denied got an install code in the clear. roll-access's
`every_credential_answered_is_revealed` holds every such route (`CREDENTIAL_ANSWERS`) to it, or
to a reason it needn't: a token made with a token is within its maker's rules, an invite link
joins only the invited person signed in, a value request's token only puts a value in. A contract
line under `docs/` that names an `rl?_…` credential for a `/v1/` route fails the test until the
route is listed. A person's own session isn't redacted here (code, agents and apps aren't member
products), so the dashboard still shows each once.

A person's token on a member product shows a credential only where its rules and its person's
session both `reveal` it: a viewer's own token never shows what their role doesn't, in a list or on
its own.

A list is judged item by item: a token with `reveal` on one database and `read` on every one lists
them all, and sees only that one's credentials (the others' are replaced). A preview's links
(`share_url` and `open_url`, in `GET /v1/previews` and `GET /v1/previews/{id}`) carry its access
token, so they are credentials too, as its QR code is.

The workspace's project list is judged by reach: a project is listed to a grant that reaches any
part of it (a rule limited to its `development` environment, or to one folder), because its name
is how a person names it (`roll run -p shop`). Environments, `unprotected` and folders aren't
asked of the list item; its project is. The same goes for a `deny`, or a guardrail
(`policy.never`), that is limited to an environment: it matches the item as well, so a token
that may read `development` but is denied `production` doesn't see the project in the list.
It can still use the project by name.

### Storage accounts

Storage acts in the account a request names: `X-Roll-Account`, else `?account=`, else the default
account. Bucket names are unique across accounts (`crates/s3-store/src/schema.rs`), but a rule
still names the account it means, so a rule for the default account's bucket never reaches a
bucket in another account:

- A bucket in a named account is `<account>/<bucket>`, so a rule
  `{product: "storage", resources: [{id: "acme/logs"}]}` reaches `logs` in account `acme` only.
  A plain bucket name (`{id: "logs"}`) means the default account's bucket.
- The default account named by its id is the same as no account named: its bucket is `logs` to the
  rules, in lists and in the audit log. A rule that says `<its id>/logs` is about that bucket too.
  Only storage knows that id, so a server asks for it as it starts. Until it has it, a token's
  requests to storage, and those that hand a bucket to a service, wait as long as storage itself
  waits for a new owner, then they are a `503`.
- A named account's bucket list is filtered to the `<account>/<bucket>` ids a token has there.
- Anything else in a named account (keys, roles, IAM) is about storage as a whole: only a rule for
  every storage resource covers it. Its audit row names the account.
- A setting that sends a bucket's contents into another one (replication) takes `admin` on both.
  Storage asks the gate about the second bucket (`roll_auth::Reach`, by the same ids): the token's
  rules, the guardrails (for an admin's session too), and an agent's token reaches none where
  `agents_ask` covers it. A rule that asks first doesn't reach it either: nobody can be asked in
  the middle of a request, so it has to `allow` it. Whoever runs roll passes because the gate says
  so (`roll_auth::Unheld`), never because it said nothing.
- The gate and storage read the account with one function (`roll_auth::account_named`), so a
  request is never decided in one account and run in another. It refuses with `400` (before any
  rule is asked): an empty `X-Roll-Account` (or one that isn't text), more than one, an empty or
  repeated `?account=`, and a header and a query that name different accounts.

### Search indices

A rule can grant some indices of a search cluster: `{id: "cl_1", index: "logs-*,metrics"}`
(the builder writes it `cl_1/logs-*,metrics`).

- It covers the index routes (`/v1/search/clusters/{id}/indices/{index}/…`: search, documents,
  bulk, mappings, the index itself) when every name or pattern in `{index}` is covered: a name
  listed, or one starting with what's before a listed pattern's trailing `*` (`logs-*` covers
  `logs-2025` and `logs-2025-*`, not `logs` or `l*`). A request's exclusions (`-logs-old`) only
  narrow, so they needn't be covered; `_all` is `*`; date math only by `*`; another cluster's
  indices (`remote:logs`) never.
- A rule's own `index` lists names and patterns only, never an exclusion
  (`logs-*,-logs-secret` is refused when the token is made). Elasticsearch's role `names` have
  none either, and the index routes and search's scoped principal read only the names. A rule
  stored with one before this was refused covers nothing. A request that excluded indices is
  approved once, never remembered (the rule would reach them), and tightening writes its
  patterns (`logs-*`).
- The cluster's own routes stay the cluster's: the index list, the console (`request`, any method
  and path as the cluster's owner), keys, branches and settings need a rule for the whole cluster.
- ES|QL (`POST /v1/search/clusters/{id}/esql`, read) takes a rule limited to some indices too: the
  row filters by index (`filters_index`), and the gate hands the product the indices its decision
  reaches (`roll_auth::IndexScope`: `Scope::indices_reaching`; a person's token held within their
  session keeps the patterns of each the other reaches too, so a narrower one stays; a request a
  person approved reaches its `ask` rules too, for that request alone; none means the whole
  cluster). The query runs as a principal scoped to them, and every
  index it reads (`FROM` and `METADATA`, `LOOKUP JOIN`, an `ENRICH` policy's sources) is checked
  there; remote clusters are refused. `…/indices/{index}/esql` runs it as `{index}`'s reader.
- Judgment lists are indices (`roll-judgments-<name>`): `…/judgments/{name}` and its
  `_from_clicks` are about that index (the catalogue's `index_named`), so
  `{id: "cl_1", index: "roll-judgments-shop-*"}` manages the shop's lists; `…/judgments` filters by
  index and answers the lists the decision reaches. `_from_clicks` also needs an allowed read of
  its body's `index` (`roll_auth::OtherIndex`), as `evaluate` does of a stored list's.
- Search checks the rest at query time as the caller: a query's reads of other indices (terms
  lookups, `more_like_this`, lookup runtime fields, `indexed_shape`, templates after rendering, and
  the bodies of reindex, ES|QL, SQL and the other query-bearing APIs) and a body's `_index` values
  stay within `{index}` (search's `control.rs`, `documents`; feature/roll-search 5db7c2602
  and fae055c31), and a document an ingest pipeline moves (`_index`, `reroute`) is checked again
  as a write at the index it lands in (ea6be2f0f). ES|QL and SQL read as the caller too (0158b6d9c):
  `FROM`, wildcards, `LOOKUP JOIN` and SQL reach only the indices it may read.
- An approval about some indices names them (`cl_1/logs-a`), and remembering it allows those
  indices only.

### Secrets' encryption keys

A rule can grant some of a project's encryption keys: `{id: "prj_1", index: "payments,pay-*"}`,
names (letters, digits, `-`, `_`) and `prefix*` patterns. Unlike indices, names are literal: a
request names one key, so `_all`, a list or a `*` in a key's place reaches no key, and an approval
remembers only a request that named one. The builder writes it `prj_1/payments,pay-*` and lists
a project's keys to tick, as it lists a cluster's indices.

It covers the routes of one key (`/v1/secrets/projects/{project}/transit/{name}/…`: encrypt,
decrypt, sign, verify, HMAC, the public key; rotating, its minimum version and deleting it at
admin), at their own actions, so a service that signs with one key needs write on that key only,
not on the project. Roll secrets checks the key again itself (`Caller::need_key`). The list
(`GET …/transit`) shows such a rule only the keys it names: the row filters by index
(`filters_index`), roll-auth lets a rule limited to some indices match such a list and no other
request that names none (secrets' health and leaks filter only by environment and folder, so a
key-limited token gets a 403 there), and roll secrets asks the grant about each key
(`Grants::reaches_key`); with none reachable it's a 403. Creating a key stays the project's
(`roll_auth::scope::sub_resources` lists the products that have such names: search, secrets and
mcp; secrets' rows name `{name}` with `.index("name")`).

### Secrets' CAs

A rule can grant signing under some of a project's CAs and nothing else:
`{id: "prj_1", index: "ca:ca_8f3e…,ca:ca_91d0…"}` (`ca:*` every CA of the project, `ca:<prefix>*`
a pattern of ids), with `write`. Vault scopes this as `pki/issue/<role>`, cert-manager as an
Issuer: a credential kept for certificates (the local agent's `--cert`, the Kubernetes injector's
`cert.NAME`, which puts it in every pod) shouldn't be able to overwrite values.

- **Why a part of the project, not a new action.** `…/cas/{id}/sign` is `write` on the project with
  `ca:<id>` as its index (`.index_named("id", "ca:")`), as an encryption key's `sign` is `write` on
  `{id, index: "<key>"}`. A rule naming a part reaches only requests naming one, so `write` on a
  CA reaches signing under it and nothing else, while every rule that signs today (the project,
  its environments, `*`) still does. A `sign` action implied by `write` was the other candidate and
  was turned down: actions don't imply each other here, a new action changes every "all actions"
  fixture and form, and it still couldn't name one CA without a part.
- **A kind of its own.** Secrets' parts are encryption keys (`payments`, `pay-*`, `*`) and CAs
  (`ca:<id>`). A key's name or pattern never reaches a CA, and a CA's entry never reaches a key, so
  no existing rule for some encryption keys (`index: "*"`) gained a CA. The encryption key list
  shows a CA-only rule nothing (a 403). `roll_auth::scope::ca_part` and `Valued::Kind` say so.
- **The CA's environments still hold.** Roll secrets asks again (`Grants::signs`): a CA that lists
  `environments` signs only for one of them (an `environment` it doesn't list is a 400), and a
  rule limited to environments signs only for a request naming one. Only rules naming a CA count
  as one here; a rule about the project or an environment decides as `write` does (#2881).
- **Approvals and the audit.** An `ask` rule's approval names `prj_1/ca:<id>` and is remembered
  as that CA alone; roll secrets' audit row names the CA (its name and id) and the environment.

### An MCP upstream's tools

A rule can grant some tools of an upstream MCP server roll fronts (docs/mcp.md, "Gateway"):
`{id: "mcpu_1", index: "search,get_*"}`, names (letters, digits, `_`, `-`, `.`) and `prefix*`
patterns, or `*` for every tool it has and gains. A name is the tool's own at the upstream
(`search`), never the name an agent lists it under (`tracker__search`). As with encryption keys,
names are literal: a call names one tool, so `_all`, a list or a `*` in a tool's place reaches
none, and there are no exclusions. A rule without `index` is the whole upstream, as before. A
rule may name a tool that isn't pinned (yet): pins change with each review, and a name reaches
nothing until the operator pins it. The builder writes it `mcpu_1/search,get_*` and lists an
upstream's pinned tools to tick.

A tool the operator gave a resource argument (docs/mcp.md, "A tool's resource") is narrowed once
more, to values of that argument: `{id: "mcpu_1", index: "create_issue:acme/site"}`.

- **Why `index`, as `tool:value`.** The resource of such a call is upstream, tool, value, and
  `index` is the selector that already names a part under a resource by a literal name. The
  value goes after the tool in the same entry, so it can't be read apart from its tool, and
  everything that reads `index` (covering, `ask`, remembered approvals, `widen`, step-up,
  tightening, the list filter) carries it with no second field to forget. `paths` was the other
  candidate and was turned down: it's rule-wide, so one rule couldn't hold `create_issue` for one
  repository and `search` for all; its match is "under a folder" (`/acme` covers `/acme/site`),
  not a name's; and it needs a canonical `/a/b` spelling, where a tool's value must be matched
  exactly as sent.
- **Entries.** `tool` (every value), `tool:value` (that value), `tool:prefix*` (values starting
  so) and `tool:*`. A tool's name has no `:` (`VALUE_SEPARATOR`), so the first one ends it. The
  literal-name rules hold: no `_all`, no exclusions, a `*` only at the end, a comma ends an
  entry, and a value is under one tool's name (`create_*:x` is refused).
- **A rule naming only the tool reaches every value; one naming a value reaches only that
  value.** `create_issue` covers `create_issue:acme/site`, never the reverse. A value rule
  reaches nothing on a tool that has no resource argument now.
- **Exactly as sent.** A request names one tool and one value, whatever the value holds: a `,`,
  a `*` or another `:` in it is part of that value, never a second name or a pattern. A value no
  rule can name exactly (a comma, a trailing `*`, a space at either end, over the 200 characters
  of `index`) is reached by a pattern or by the tool; its approval isn't remembered, `widen`
  and tightening propose the tool alone for it (`rule_index`), and an OAuth connection's step-up
  proposes nothing for it (what a client sends never shapes the rule its person is shown).
- **Where the value comes from.** The gate reads it from the call's JSON body, parsed once
  (`Act::Pinned` rows read the body; `upstreams::Pinned::resource_value`), and hands the route
  that parse (`DecidedPin`). A missing or non-string argument is a 400 to a grant that reaches
  the tool for some value, never "every value". `POST /v1/access/check` decides the same way,
  from the `body` it's given.
- **Listing.** A tool is listed to a grant that reaches any value of it: `reaches_tool` asks
  with the tool as `index` and `filters_index`, which on a tool's name means "value by value".
  `Scope::values_reaching` is what the grant is then told.

A tool the operator gave argument constraint sets (docs/mcp.md, "Argument constraints") is
narrowed by its arguments: a rule `"within": "small"` reaches only calls whose arguments meet the
tool's set `small`, and a call outside it is decided as if that rule didn't match.

- **Why a rule field, as `unprotected` and `hours` are, and not `index`.** A set narrows by what a
  call sends, not by what it's about, so it isn't a name under the resource: a field leaves
  `index`, its covering, approvals and widening as they are, and `Rule::matches` decides it with
  the rest of the rule. It only narrows: a rule within a set covers only rules within the same
  set, so tightening and an exchanged child keep it, and the builder shows such rules as they are
  rather than editing them without it.
- **What it reads.** The gate checks the call's `arguments` (parsed once, as for a resource
  argument) against the tool's sets (`upstreams::Pinned::met`) and hands the evaluator which held
  (`roll_auth::scope::Args::Checked`). Listing hands it `Args::Any` (a rule within a set lists the
  tool), anything else `Args::None` (it reaches nothing that isn't a call). An argument that's
  missing or of the wrong type isn't within a set that names it.
- **Not remembered.** An approval of a call of a tool with constraints is approved once: a rule
  remembered from it would name the tool, and so reach every argument.

- It covers the call of one tool (`POST /v1/mcp/upstreams/{id}/tools/{tool}/call`; the row names
  `{tool}` with `.index("tool")`) at the action that tool was pinned with, or the stricter one
  the operator holds it at: `read` on `search` runs it only if it was pinned as a read and isn't
  held at more. The gate decides it; the gateway checks nothing.
- `/v1/mcp` lists a token only the tools a rule of its reaches (search mode too), and
  `GET /v1/mcp/upstreams` keeps an upstream such a rule reads (the row filters by index,
  `filters_index`) and answers only those tools in its `tools`. Both ask the grant about each
  tool (`roll_mcp::gateway::reaches_tool`: `Grant::allows` with the tool as the resource's
  `index`).
- An upstream's pinned prompts and resources are read through routes of their own
  (`…/prompts/{prompt}/get` and `…/complete`, `…/resources/{resource}/read`), each `read` with
  the prompt's or resource's own name as `{index}` (`.index("prompt")`, `.index("resource")`), so
  the same `index` names them: `"index": "search,triage"` reaches the tool `search` and the
  prompt `triage`, and a name a tool and a prompt share reaches both. `/v1/mcp`'s `prompts/list`,
  `resources/list` and `resources/templates/list` ask the grant about each, as `tools/list` does.
- The upstream's own routes stay the upstream's: reading one (its pinned definitions, for whoever
  reviews it), reviewing, removing and its connections need a rule for the whole upstream.
- An `ask` rule on some tools asks about the tool called. The approval names it
  (`mcpu_1/search`), and remembering it allows that tool only. A refusal's `widen` link and an
  OAuth connection's step-up propose that one tool too, and tightening a token to what it used
  writes the tools it called.

### Secrets' keys

A secrets rule can reach only some keys of the folders it names: `keys: ["STRIPE_KEY"]`, 1–64
exact key names (no patterns: `STRIPE_*` is refused), on product `secrets` only. 1Password and
Doppler grant one item or secret the same way; before, the smallest grant was a folder.

- **Matching** (`Rule::matches`): a request about one key (`…/secrets/{key}` and everything under
  it: its value, versions, TOTP code, rotation, hosts, purge; the row's `.key("key")`) matches when
  the key is one of `keys`, and environments and folders still narrow it. A request about no key
  matches only where the row answers or writes key by key (`filters_keys`: the folder's list, its
  values, its digest and a watch's delta, a resolve, a batch of changes), and roll secrets asks
  the grant again per key, so it answers those keys alone and refuses a batch naming another (it
  names them). A keyed token's digest is over its keys alone, so it watches (`roll run --watch`,
  `roll secrets agent`, the SDKs) and no other key's write moves it. Anything else about the
  folder (a `.env` import or diff, a promote, health and leaks, which filter only by environment
  and folder) is a 403. Its message says the token reaches only some keys of that folder and what
  it asked needs a rule without keys (the folder, never a key). A list, a create or the product
  as a whole never matches a rule with keys.
- **Covering**: a rule with keys covers another only if the other's keys are a subset of its own;
  one without keys covers a keyed one, never the reverse. Remembering, tighten and step-ups go by
  this, so a keyed approval can't be remembered as a rule over the folder.
- **Inside roll secrets**: `Scope::key` names the key a check is about, and `Scope::by_key` a
  folder answered key by key; what imports and bases show through needs the key in both folders.
  A person's reference to one key (`bind_ref`, `resolve_as`, `use_once`) is checked at that key,
  so a maker limited to it can bind it; its digest is then the key's own.
- **Clients**: `roll secrets tokens create … --key STRIPE_KEY` (repeatable), `roll token create
  --product secrets --key …`, the builder's Keys field on the secrets row, the Secrets page's
  token form, and Terraform's `roll_secrets_token` `keys`.
- **Older nodes** refuse a rule field they don't know, so during a rolling restart a node from
  before `keys` reads such a grant as no rules (`Store::get` parses rules with
  `unwrap_or_default`): every request is denied there, or asks when `ask_otherwise` is set; never
  wider. A remember written by such a node would drop the grant's rules; restart every node before
  making keyed tokens.

### Time windows

A rule can hold only at some hours of the week, as GCP IAM conditions on `request.time` do:
`"hours": {"days": ["mon", "tue", "wed", "thu", "fri"], "from": "09:00", "to": "18:00", "tz":
"Europe/Berlin"}` allows production deploys only in working hours.

- **Outside the window the rule doesn't match**: it isn't about the request at all, so the
  token's other rules decide (another rule may still allow or ask; with none, `ask_otherwise`
  asks, else it's refused). A rule without `hours` holds all the time.
- **The window**: from `from` until `to` (`HH:MM`, `to` not included) on each of `days` (every
  day when left out), in the IANA zone `tz`, daylight saving included. A window with `from` after
  `to` crosses midnight and belongs to the day it starts: `fri` 22:00–06:00 holds into Saturday
  morning, not on Friday morning.
- **Refused at creation** (`Scope::problems`): a field `hours` doesn't have, a time that isn't
  `HH:MM` (00:00 to 23:59), `from` equal to `to` (leave `hours` out for all day), an unknown zone,
  and `days` that are empty or name anything but `mon` … `sun`.
- **Where it's decided**: once per request, at the gate's clock, in the one matching path every
  decision uses (`Scope::at(now)` decides each window before `Scope::decide`; a rule whose window
  wasn't decided never matches, so nothing can skip it). Remembered approvals, `grant_reaches`
  and "Who can do X" decide the same way.
- **Asking at a time**: `POST /v1/access/check` takes `at` (RFC 3339) in its body, and
  `GET /v1/access/reach` in its query (`&at=2026-12-07T08:30:00Z`), deciding every window for
  then instead of now. What the token holds (its expiry, rules allowed for a while) is as now.
  The `access_check` and `access_who_can` tools take `at` too.
- **Covering** (making a token within another, remembering, tighten): a rule with hours covers
  less than the same rule without them, so a token with a window never makes one without. One
  window covers another only when, in the same zone, it holds at every minute of the week the
  other does (09:00–20:00 covers 09:00–18:00 on weekdays); windows in different zones never
  cover each other.
- **Agents**: an `agents_ask` entry takes `hours` too, and asks only inside its window ("ask
  before a deploy at night": `{"product": "apps", "actions": ["deploy"], "hours": {"from":
  "18:00", "to": "08:00", "tz": "Europe/Berlin"}}`).
- **Clients**: the builder's "Only between" puts one window on every rule it makes.
- **Older nodes** refuse a rule field they don't know, so during a rolling restart a node from
  before `hours` reads such a grant as no rules (as with `keys`): never wider. Restart every node
  before making tokens with windows.

### Quotas

A rule can allow at most so many requests a day of an action: `"quota": {"write": 50}` on a rule
that allows `write` lets a token make 50 writes a day through that rule. The quota is the grant's,
so a person's grants add theirs up; the policy's `max_tokens_per_person` bounds how many there are
("Caps per person"). Past it the rule **asks**
a person instead of allowing, so an agent in a loop stops at the count, and a person can still
let it go on. Counts, not money: billing isn't roll's yet, and a request count is what a person
can read and set. Requests a minute ("Rate limits") protect roll from a flood; a quota bounds
what a token does in a day.

- **What's counted**: the requests a rule allowed, for each action it has a quota on, per grant,
  per rule and per UTC day. Asking is never counted (an approved request ran on a person's yes,
  not the rule's), and neither is an action the rule has no count for (`{"write": 50}` leaves
  reads alone). A request that needs several actions (a git push's ref updates) counts each.
  It's counted when the gate decides, before the product runs, so a call that fails still counts:
  the safe direction for a limit meant to stop a runaway agent.
- **The day is UTC's**, for every rule, with or without `hours`: one reset time per token
  (00:00 UTC, the answers' `resets_at`), whatever zones its windows are in. A window's own zone
  would give two rules of one token two different days, and a night window (22:00–06:00) would
  count across two of them.
- **Past the count**, the rule's `allow` for that action reads as `ask` and the token's other
  rules decide again (another rule that allows without a quota still allows; with none, the
  request asks). The approval is the usual one ("Approvals"): approved, it lets that one request
  through; remembered for a while ("Remembered approvals"), the rule it adds has no quota, so the
  same action on the same resource is allowed past the count until it ends. There's no second
  kind of approval. The pending answer says it (`approval_pending`, "this token is over its quota
  of 50 write requests today (50 used…)", `quota: {action, quota, used, resets_at}`), and the
  approval's summary starts `over quota:`. A read-only secret (`scope=read-only`) never asks: past
  its quota it's refused, `403 over_quota`, until the day ends. roll's own quiet calls (an MCP
  completion, a lookup) are refused rather than asked, as for any ask.
- **Where it's counted**: one row per grant, rule, action and day (`quota_use`) in roll-access's
  database, added to in one `code_sql` write per request (SQLite on one node, the system
  database's `access` schema on a fleet), so every gate of a fleet counts the same day's use and
  none caches it. Rules are named by a hash of what they're about (their JSON without `actions`
  and `quota`), never by their place in the token, which an edit moves: changing a count or an
  action keeps the day's use, changing what the rule reaches starts it again, and a read-only
  secret's narrowed rules count with the token's. Days before yesterday are pruned with the audit
  log.
- **Cost**: only a request whose deciding rule has a quota for its action touches the counter (one
  write: a read and an upsert); any other request costs what it did before. A hop to an owner was
  counted where it was decided; a person's session has no quotas.
- **Covering** (making a token within another, an exchange, remembering, tighten): a rule with a
  quota covers another only when, for each action it limits that the other allows, the other has
  a quota no larger; a rule without one covers any. So a token with a quota never makes one
  without. Tighten keeps a rule's quota on the actions its narrower rules keep.
- **Exchanged children** ("Narrowing a token for a sub-agent") have counts of their own, and each
  of their requests is counted against their ancestors' quotas too, in the same write: the parent's
  rule that allows the request (and the grandparent's, two deep at most) is charged as if the
  parent had made it, and past either count the child's request asks. So 20 children of a token
  allowed 50 writes a day make 50 writes between them, not 1,000, and exchanging again doesn't
  start a fresh count. A child whose own rule has no quota for an action is within a parent rule
  with none, so nothing is charged above it.
- **Refused at creation** (`Scope::problems`): a quota naming no action, or an action the rule
  doesn't allow (only allowed requests are counted), and a count outside 1 to 1,000,000.
- **Seeing it**: `GET /v1/access/tokens/{id}` answers `quota_use: {today: [{rule, action, quota,
  used}], resets_at}` for a token with quotas. `POST /v1/access/check` answers `decision: ask`
  with `why: "would ask: over its quota of 50 write requests today (50 used…)"` and `quota`, for
  the day of its `at` (so a check for tomorrow answers as the count starts again). The audit row of
  an ask past a quota (and of the approved request) names it: `rule: {kind: "over_quota", action,
  quota, used, grant?, rule}`, `rule` the rule whose count was spent, `grant` the ancestor's id when
  it was an ancestor's.
- **Clients**: rules are JSON wherever a tool or a route takes them, so `quota` needs nothing new
  over MCP. The builder's "At most … a day" puts one count per action on every rule that allows
  it.
- **Older nodes** refuse a rule field they don't know, so during a rolling restart a node from
  before `quota` reads such a grant as no rules: never wider. Restart every node before making
  tokens with quotas.

### Presets

The builder starts from a preset and the user narrows or widens it (`GET /v1/access/catalog` has
them; `project` means the workspace project the user picks).

| preset | rules |
| --- | --- |
| Read only | every product, `*`: `read` |
| Agent, asks before destructive ("Ask first") | every product, `*`: `read` `write`; `delete` `reveal` `deploy` ask |
| This project only | every product, the project: `read` `write`; `delete` `reveal` `deploy` ask |
| Dev environment only | every product, the project, environments `development`: `read` `write` `delete`; `reveal` ask |
| Developer's CLI (`roll login`'s only) | every product, the project: `read`; `write` `delete` `reveal` `deploy` ask. And where the environment isn't protected (`unprotected`, never `production`): `read` `write` `reveal`; `delete` ask |
| Previews only | every product, `*`, environments `preview`: `read` `write` `delete`; `reveal` ask |
| Full access | every product, `*`: every action (expiry still applies) |

**What the consent screen starts from** (`startOf`, `apps/dashboard/src/lib/consent.ts`; the user's
request, so connecting an agent is one yes): full access when the answer stays on the computer the
browser is on (a loopback or an app's own redirect, `roll login` too). A website, and any device
code, start from "Ask first" whatever they ask for, because anybody can send either. A client that
asks for one narrower preset starts from it; one that asks for every preset there is asks for none.
Where the policy would make full access wait for an admin, it starts from "Ask first" too. Full
access, "Ask first" and read only are the screen's tabs, so any other is one click. "Connect an
agent" (Home's and Connections' top bar) offers the same three and starts from full access too.

Presets ask before they reveal (#354), with two exceptions: `full`, and `developer`, roll's CLI's only. It's
offered on `roll-cli`'s consent and device pages alone and isn't in `scopes_supported`, and a
consent or a device's approval refuses its rules (any rule limited to `unprotected` environments)
for every other client. A client's name is its own claim (RFC 7591 §5): one registered as "roll
CLI" with any redirect, or a device code started under any other client, never gets it. A device
code started under `roll-cli` itself can still be sent to a person (RFC 8628 §5.4), and approved
with `developer` it reveals their unprotected environments without asking, as `gh auth login`'s
device codes give whatever they ask. Its page says when it was asked from another network than the
browser's, which signing in over SSH also does, so the page, not the network, is what to read
before approving. A person's own
CLI acts within their session, so it reveals without asking only where their role already does
(docs/members.md, D3). Protected environments, production included, still ask, as do delete and
deploy; agents' calls with such a token are still held by an admin's `agents_ask`; and the consent
screen says above **Allow** that the rules reveal without asking. Asking per reveal would make
`roll run` ask again for every environment and key, as Doppler's and Infisical's CLIs don't.
Decided 2026-12-02 with roll MCP (#1637).

## Evaluation

One function, `roll_access::evaluate`, in front of every route rolld serves. On every request:

1. **The token.** Look up the presented token's SHA-256 in the store. There is no cache, so a
   revoked token fails on its next request, on every node. The operator token and products' own
   credentials skip this; a request with neither passes or fails as it always has.
2. **The grant.** It must not be revoked or expired. The client's address must be in `ip_allow`
   when that's set (the peer address, or the edge's forwarded address when rolld is behind the
   edge, which hands the client's address over as the connection's own). `X-Forwarded-For` counts
   only from the peers in `ROLL_TRUSTED_PROXIES` (CIDRs or addresses: a load balancer in front of
   the edge), every line of it, and the client is its right-most entry that isn't one of them; an
   entry that doesn't parse stops the walk at the peer. With none listed the header counts for
   nothing, so a request that reaches the API listener directly can't name its own address. A
   wrong entry stops rolld. MCP tool calls carry the address the gate worked out, and the same
   address is what open registration's per-network limit counts.
3. **The route.** The matched route pattern and method find the catalogue row: an exact row (one
   naming the method beats `*`), else the longest prefix row. Routes that are a product's own
   router in disguise (tasks' `{*rest}`, storage's `nest_service`) are matched by the request's
   real path. The row gives the product, the action (from the body where it depends on it), and
   how to find the resource. No row: 403 `operator_only`.
4. **The rules.** Collect the rules whose product and resources match. The action's outcome is the
   most permissive among them (`allow` beats `ask`); no rule with the action means 403.
   **The guardrails** come after: an entry of the policy's `never` that matches turns the outcome
   into a 403 `policy_never` ([Guardrails](#guardrails)).
5. **Ask** pauses the request for a person ([below](#approvals)).
6. **Allow** sends the request on as the operator would make it, with the grant in its extensions
   (`roll_auth::Grant`: id, name, kind) so the audit log and products know who it was. Lists and
   creates are filtered or placed as above.

The decision is the same wherever the request comes from: the HTTP API, the CLI, or an MCP tool
(whose call is one request through the same router, with the same token).

A request forwarded to another node is evaluated again there, which is cheap (one indexed
read): roll code's repo owners get the request as it was, and the signed hops to storage's metadata
owner and the tasks cell's leader (`/internal/storage/control`, `/internal/tasks`) are decided as
the original request their header carries (`x-roll-storage-uri`, `x-roll-tasks-uri`), and only
their own product's (a storage hop carrying a workspace route is refused: another product's row
would decide while storage's handler ran it). Those routes
take only signed requests, so nobody outside the cluster can put a path there. On the owner:

- the client's address is the one the first node saw (`x-roll-code-client`, signed), so IP
  allowlists hold on a fleet;
- a node that allowed the request for a grant says so in the hop's signature
  (`x-roll-code-decided: <grant id>`, `roll_cluster::Decided`). For that grant the owner doesn't
  ask a person a second time, and doesn't log the request again; it still denies whatever the
  grant's rules deny there, and a revoked token stops there too. A hop from a node that didn't
  decide it (a public listener in front of the tasks leader) is decided in full. When it passed on
  a person's approval of an `ask`, the value is `<grant id>:asked`, passed on by every hop after:
  the owner skips asking either way, and only this tells an approval from an allow (what an
  approved ask reaches, such as search ES|QL's indices, follows it). An owner on an older roll
  reads no grant there and decides again, so a rolling restart fails closed;
- roll's own work for a grant (`roll_auth::ActAs`: an MCP Events webhook delivery reading its feed)
  has no token to forward, so the hop names the grant (`x-roll-code-acting: <grant id>`,
  `roll_cluster::Acting`, signed with a tag of its own) and the owner's gate acts for it again
  (rolld's `act_as_from_hop`: only from a verified hop, never beside a token), looking the grant up
  as it is now;
- a call through roll's MCP server stays one (`x-roll-code-mcp`, signed with a tag of its own;
  docs/mcp.md, "How it works"): `agent` for a call the first node's gate decided as an agent's, and
  `mcp` for any other, a person's session's included. `accept_forwarded` turns it back into
  `roll_auth::AgentCall` or `roll_auth::mcp::McpHop` before the gate runs, so the products'
  `through_mcp_server` holds on the owner, and a route only a person's own session may call
  refuses it there too. A hop without it is unmarked, and an unsigned one is a 401.

### What the gate reads of a body

Some requests are decided by what's in their body: SQL, a command, the links of a new service. The
gate reads such a body once (`roll-access/src/body.rs`), and only when the path leaves something to
decide: whoever may do nothing with what it names is refused first.

- Of its fields those that can decide a route are read whole (`body::READ`), and short ones (4 KiB).
  Of any other the gate sees that it's there. The product reads the body as it came.
- A body is up to 4 MiB, else 413 `too_large`. It has a minute to arrive, and a second more for each
  32 KiB. Lists that name other resources have 100 entries at most.
- A node reads so much at a time for all, and for one person with all of their tokens. A grant without a
  person (a bot's turn nobody asked for) counts as the project's that its rules name. The operator has
  room of their own. While there's no room a request waits up to 5 seconds, then it's a 503 `busy`: send it again.

A new field that a route is decided by goes in `body::READ`: `what_the_code_names_is_read` and
`what_decides_is_read` (every body of `body-rows.txt`) fail until it does.

### People's sessions

A signed-in person who isn't an admin (D9: roll's admin accounts stay the operator) is a grant too
(docs/members.md, "Evaluation"). On a route their session may call (`Access::User`,
`Access::UserOrCredential`), rolld's gate hands the request to the evaluator
(`Authorizer::handle_session`), which builds `GrantKind::Session` from their memberships now (one
indexed read in the workspace, never cached) and, on a **member product's** row (workspace and
secrets in v1, previews and search in v1.1, `roll_auth::roles::MEMBER_PRODUCTS`), decides it as a
token's: the row, the resource, the rules (and, since, the MCP gateway's upstreams, Postgres, Redis
and roll apps). Making a project is the person's own
(`catalog::PERSON_OWN`), and so is a search cluster made without `X-Roll-Project`
(`catalog::PERSON_OWN_UNPLACED`). Every other route goes on as it did.

- The roles are fixed rule templates (`crates/roll-auth/src/roles.rs`, one module holding the open
  decisions D1–D9). A rule may carry `unprotected: true`: it matches only a resource whose
  environment the product says isn't protected (`Resource::protected`: secrets, an environment
  with a protection policy; a resource whose protection isn't known matches no such rule), and
  never an environment named `production`, protected or not. It only narrows, so a token can
  carry it too. A create matches it only where the product makes the new resource unprotected
  (`catalog::Row::makes_unprotected`: a Redis database, whose `protected` mark starts off; asking
  for it protected is `admin`), and never in `production`.
- A project the session's rules don't name is a 404 (as the workspace answers); one they do is a
  403 that names what the role lacks, the weakest role that may (`roles::weakest_allowed`), and
  that a project admin changes roles. A list it can't see whole is filtered; a session never asks,
  and neither does a person's token that wasn't made to: its rules can't reach past their roles,
  so its refusal points at a role, not at the token's rules.
- A canvas proves nothing for a person's grant (their session, or a token of theirs): on a member
  product, a resource a project's canvas holds is in that project for their rules only when the
  project trusts it (`Workspace::trusts`: its home, or one of the project's owners' own;
  `Access::resource_as`). A resource in none of their projects is a 404 worded as for a missing
  one, with no role hint (that's only for a project they're in). Products that aren't member
  products yet keep the canvas as it is, except where the product keeps the project itself
  (`Resolvers::project_fn`): a preview is in its project, and a roll apps service is in the
  project apps has it in (`services.project`), whatever canvas its card is on, so a move or an
  accepted transfer changes who reaches it in the write that moves it.
- A person's token is held within their session on a create too, whatever its own rules say: it
  never makes anything in a project its person isn't in (404), nor where their role doesn't let
  them (403). A create naming no project is refused the same way (previews'), except where it's
  the person's own (`catalog::PERSON_OWN_UNPLACED`: a search cluster of theirs). What a request
  hands its resource from others (`lends`: a branch's parent, a remote) the session must reach
  too, or it answers 404. An allowed create in a project carries the project the gate decided it
  by (`roll_auth::InProject`); a product makes it there from that, never from the header.
- What a person owns themselves stays theirs beside their projects: a product registers it
  (`Resolvers::owned_fn`; search's clusters), and the person's grant gets a rule with every action on
  each, by id.
- A person's allowed request carries `roll_auth::Reach`: the same decision, asked about another
  resource of the product by id, resolved the same way. Asked about the route's own resource, it
  answers the gate's decision there, its indices included: the request's actions and `read` are
  allowed, anything else is decided on the same indices (a token limited to some indices of a
  cluster reaches the cluster in them). search narrows lists and checks a remote cluster with it.
- `POST /v1/access/check` decides a person's token as the gate does: held within their session,
  and on what the request lends. What only a person does, or only their signed-in session, is a
  `deny` there for a token too, with the gate's own `code` (`not_a_person`, `needs_session`).
- A session's request that changes something (anything but a GET, HEAD or OPTIONS) is an audit
  row, allowed or refused (`source: "session"`, "Audit" below): who, the route, what it was
  about and how it ended. Its reads aren't rows. search also records what anyone changes on a
  cluster through `/v1/search`, a session's requests included, as `source: "product"` rows
  (`product=search`, `cluster.delete`, `cluster.allowlist.set`, …; resource the cluster's id) and
  in that cluster's own audit log (docs/search/README.md, "Audit log"). Membership changes have rows of their own too
  (`product=workspace`: `member.invite`, `member.accept`, `member.role`, `member.remove`,
  `member.leave`, `home.set`, …).
- A person (their session, or a token of theirs) puts a resource on a canvas, or makes a project
  its home, only when `Owners` says it's theirs (their repo, their search cluster), or when it's
  already at home in that project. Their grant's rules never count for this: a token can name any
  resource. Taking a resource off their project's canvas is the project's `write`, whoever put it
  there. The operator's tokens keep the rule of `admin` outright on the resource where it is.

On an open daemon (loopback, no `ROLL_ADMIN_TOKEN`), requests without a token still pass, and a
request **with** a scoped token is still evaluated. That keeps a well-behaved client to its rules,
but it contains nothing: whatever holds the token can drop it and act as the operator. Scoped
tokens protect a daemon that requires `ROLL_ADMIN_TOKEN`; the dashboard says so on an open one.

## Guardrails

Some things nobody should do, whatever their own grant says: delete a production database, reveal
production's secrets to an agent. AWS says so for an organisation with service and resource
control policies, GCP with deny policies. In roll it's the policy's `never`
(`PUT /v1/access/policy`, **Connections → Rules for your team**, Terraform's `roll_access_policy`): rules hold
no exclusions and an effect is only `allow` or `ask`, so without it the only way to say "never"
was to audit every grant.

```json
{
  "never": [
    { "product": "postgres", "resources": [{ "project": "prj_live" }], "actions": ["delete"], "reason": "production databases are deleted by hand" },
    { "product": "secrets", "actions": ["reveal"], "environments": ["prod*"], "agents_only": true }
  ]
}
```

- **An entry is a rule's shape with no effect:** `{product, resources?, actions, environments?,
  paths?, keys?, agents_only?, outside?, reason?}`. `resources` is a rule's (`"*"` when left out; an `index`
  goes on an `{id}` selector, as in a rule), and it's matched by the rule's own matching
  (`Rule::matches`), checked by the rule's own checks (a shape a rule can't have, an entry can't
  either), so what an entry names is exactly what a rule naming the same would reach. Up to 50.
  `agents_only` limits it to requests made through roll's MCP server, as `agents_ask` is.
  `reason` is the operator's words, in the refusal. `outside` (mcp only) names a tool's argument
  constraint set (docs/mcp.md, "Argument constraints"): the entry refuses only calls whose
  arguments don't meet it, so "never refund more than 10,000" is
  `{"product": "mcp", "resources": [{"id": "mcpu_x", "index": "create_refund"}], "actions":
  ["write"], "outside": "cap"}`. A call whose argument is missing or of the wrong type isn't within
  the set, so it's refused; anything that isn't a call isn't about it. The refusal names the set's
  constraint the call missed (`guardrail.unmet`), never the value.
- **`environments` only where a request says one: apps, previews and secrets;** `paths` only on
  secrets. Everywhere else roll can't tell which environment a request is about (a Postgres
  database is in a project, not in an environment), so an entry limited to one, or one for `"*"`,
  is refused when it's added (400): name the project or the resources instead. One saved before
  roll refused them holds everything it might be about, `never delete postgres in production`
  every Postgres database, and its refusal and the checkup say so. A request about a preview
  says `preview`, never `pv-12`: an entry that names one by its own name is refused when it's
  added, and one saved before holds in every preview. `agents_ask` and `approval_rules`
  count a request that says no environment as covered too, but not one about a preview for an
  entry that names `pv-12`: write `preview` there.
- **Checked last, by the one evaluator,** after the grant's outcome: an entry matching the
  request's resource and action (any of them, for a request that needs several: a push's ref
  updates), a copy's source or a link's lent credentials refuses it with 403 `policy_never`,
  naming the entry (`guardrail: {index, text, entry}`) whatever the grant decided. No approval gets
  past it: one isn't opened, one given before (sent again with `X-Roll-Approval`) doesn't count,
  and a remembered one doesn't either. The audit row is a `deny` whose `rule` is `{kind: "never",
  index, text, allowed_by}`: the entry, and the grant's rule that had allowed or asked
  ("Which rule decided"), so the audit log shows it as "deny, by the policy". A guardrail about a
  product takes the items it names out of a list of it (a list is refused whole only by an entry
  about every resource), and an entry about `reveal` takes credentials out of answers, as a
  narrower rule would; the product's own second checks through the grant
  (`roll_auth::OtherIndex`, `Reach`, `Capable`) are held too, so a route that also answers a new
  password doesn't (and is refused to an admin signed in, whom the product asks nothing). An admin's session is held on the request's
  own resource, a copy's source, a link's credentials and the second bucket a storage setting
  sends into, on every node a request passes, and a `reveal` entry takes credentials
  out of its answers; a list an admin reads isn't filtered (only an entry about every resource
  refuses it). A route that answers across environments or
  folders itself (secrets' health, scans and events) is refused whole by an entry limited to some
  of them: roll can't take a guardrail's findings out one by one there. Where a product decides a
  second resource through `Grant::allows` inside its handler, that resource is decided by the
  grant alone (the guardrail holds the request's own resource).
- **A repo is held by what it is, not by its name.** An entry about `code` that names a repo stays
  on that repo when the operator's own token renames it, moves it to another owner or renames its
  org (nobody else can, below): the policy then says its new name (`GET /v1/access/policy`, the
  refusal, a Terraform plan). A repo that takes the old name isn't held; one made under the name of
  a repo that was deleted is. While an entry names a repo that isn't there yet, it's about the
  first one of that name. This is only for `code`: an entry for `"*"` that names something goes by
  the name alone, and so do a project's canvas and the rules of a token. A refusal says the whole
  entry, so whoever is refused on one repo reads the names of the others in it: a repo whose name
  is private gets an entry of its own.
- **One that can't be judged holds the request:** when roll can't read which project a resource is
  in, or which repo it is, an entry that names projects or repos might be about it, and when it
  can't look up what a path names (an endpoint's database, a change's repo, a cluster by its name)
  so might one that names ids. A request it would refuse then gets 503 `unavailable` ("roll couldn't
  check its policy for this just now; try again"), an admin's too, never a refusal naming the entry;
  a list leaves the item out, and an answer comes without its credentials. An entry about other
  actions, or one that names none of these, is judged as ever.
- **A project's guardrail counts what's at home there, card or not.** A database made in a project
  and shown on no canvas, or only on another project's, is still that project's for an entry that
  names it. Only entries count it: what a rule allows is as it was, so an operator's token for the
  project reaches it only once its card is there. When roll can't read where something is at home, the entry
  holds it as above. Only requests are held: a service that runs goes on.
- **Which repos it names is read from roll code, and no request waits for that.** roll asks beside
  the requests and goes by what it knew last meanwhile, so a rename shows in the policy within
  seconds, while the renamed repo is held at once. Only reading or saving the policy, or a what-if
  on one, waits for the answer, three seconds at most to read it and six to save it or try one out.
  When roll code can't say, an entry stays on the repo it was last known to be about. Only a name no
  server ever looked up leaves open which repo it is: requests about repos that the entry would
  refuse get that 503 until it's known. With no entry about a repo, roll code isn't asked. A server
  that starts waits to know them before it's put into service, a minute at most.
- **A policy that can't be read isn't "no policy":** the last one a server read stays in force, all
  of it (guardrails, approval rules, allowed clients, idle limits), for an hour: longer than a
  slow database or a release lasts, so neither is noticed, and not for good, so a server left
  behind doesn't go by guardrails changed since. It's read again a second later, by one request at
  a time however many wait. Approving a request, and reading or changing the policy, take the one
  stored now: 503 meanwhile, and the request stays open. A server with none to go by answers 503
  `unavailable` to everything the policy could be about; the operator's own token goes on, and
  signing in does. It isn't put into service either: until it has read the policy once its
  `/healthz` fails and its log says why, and the next build says it's ready only then
  (docs/cloud/README.md, "Healthy"). The same holds for a stored policy a server doesn't
  understand: every field is known or the whole policy is refused, so a field added to it is stored
  only once every server knows it (two releases), and a build that doesn't know one stops its
  release at the first node. `GET /v1/access/policy` says `policy_unreadable` then, and only the operator's own
  token writes over it.
- **A storage credential is held by what's said of the buckets it opens.** An access key
  (`POST /v1/storage/keys`) and a role's session ask about each bucket in `buckets`, as a request
  to it would: `read` and `reveal` for one that only reads, `write`, `delete` and `admin` too for
  any other. One that names no buckets opens every bucket of its account, those made later too: an
  entry about any one of them, or about any project, refuses it, and the refusal says to name the
  buckets. A session is asked by what it names. The developer API's service key opens every bucket
  too. Its settings (`GET /v1/storage/api`, `PUT …/api/auth`) are answered without it then,
  `"[redacted]"`, and `left_out.service_key` says which entry keeps it out and that only the
  operator's own token changes that; a rotation (`POST …/api/keys/rotate`) is refused. The CDN
  Worker's keys (`GET …/cdn/worker?secrets=true`) sign links to every account's files: an entry
  about any bucket or project keeps them out the same way. A key made before the entry goes on
  working until it's deleted, and so does a Worker that has its keys. An entry about a bucket isn't
  asked about storage's IAM yet (users' keys, policies, who may take a role): one that has to hold
  there too is about all of storage and names `admin`.
- **It binds everyone:** tokens, OAuth connections, machine clients, enterprise apps' connections,
  workloads' tokens, exchanged children, people's sessions, and admins: their sessions (which act
  as the operator, so no rule decides them; the gate hands them to the evaluator's guard on every
  method, `Authorizer::handle_admin`) and their tokens. Only the operator's own token
  (`ROLL_ADMIN_TOKEN`) passes, as break-glass, and an open daemon (no operator token, loopback only)
  with it. Decided 2026-12-01 and kept 2026-12-02 (safest): admins are bound too, because an admin's
  session or token is the account an attacker most wants, and the operator's own token stays the
  break-glass. `exempt_admins: true` lets admins pass too, one field, if a deployment wants it.
- **roll secrets asks for what only it can tell** (`roll_auth::Guarded`, which the gate puts on
  the request; `roll-secrets/src/never.rs`), so an entry on an environment, a folder or a key also
  holds a request that takes it in without naming it.
  - **Refused:** what opens, changes or deletes it, also when it's only part of what was asked: a
    project's backup, its restore or its delete; an environment's delete, or a delete of a folder
    above; purging a key's history; what a promote, a move, an import or a rollback takes from
    elsewhere, also when it only shows through there; an environment made on a base that shows it;
    setting a value that references it; a sync, a share, a key's hosts or a gateway that would hand
    it on later. The refusal is the gate's (`policy_never`, with `guardrail`) and says which part
    to ask for instead. So is renaming an environment out of an entry that names it (or when roll
    can't read what its entries call it: try again), a question about the place itself (comparing
    with it, its audit rows), and a list that can't leave a part out (share links, required keys).
  - **Left out, and said:** a list over the project (a search, the grid, the audit log) goes on
    without it, and the answer's `Roll-Policy-Left-Out` header names the entries that took
    something out (`never[0] never read secrets in production`): the `roll` CLI prints it, roll's
    MCP server adds it to a tool's text. A folder's values go on without what they take from there,
    each named in `problems` with the entry. A promote of a whole folder goes on without what
    only shows through there, and says so in the header. An admin's lists aren't shortened.
  - **Never refused by roll secrets:** pausing or ending something (a sync, a request for a value,
    a lease, a placeholder). What was made before the entry goes on until it's ended.
- **Changing them.** The policy is the operator's (no grant changes it). An admin signed in, or
  whoever holds their session, may add guardrails but never take one away or change one, nor set
  `exempt_admins`: that's a 403 for anyone but the operator's own token. A compromised admin
  account could otherwise lift the guardrail and then do what it held, so a guardrail is only as
  strong as the token that can remove it. The alternative, letting admins change them freely,
  made `never` binding on admins in name only.
- **Moving something out of one is changing it.** An entry that names a project loses what leaves
  that project, so a request that takes something out is refused as loosening the policy is: 403
  `policy_never` naming the entry, for tokens, connected apps, bots, people and admins (under
  `exempt_admins` too), whatever the entry's actions and environments, and only the operator's own
  token goes on. The ways out are the catalogue's (`Row::takes_out`): its card off the project's
  canvas or onto another, another project as its home, deleting the project, a repo's transfer or
  another name (its org's too: a canvas and an entry keep a repo by its name), and a service's move,
  its offer to another owner and the accept. Moving something in, or around inside, asks nothing;
  nor does taking away a card of something at home elsewhere, which was only shown there. It's
  asked before anyone is asked to approve the request, and again in the write that moves it
  (`roll_auth::Fixed`). An entry that names one resource by its id holds a repo's rename the same
  way, and an org's for its agents and packages.
- **Who can.** `GET /v1/access/reach` leaves out the principals a guardrail refuses and names
  the entry ("Who can do X").
- **Everything else follows.** `POST /v1/access/check` answers `deny` with `code: policy_never`
  and the entry (an MCP call's check, or one with `agent: true`, meets the agents-only entries
  too), so `roll token test` and the token builder see it. A token whose rules lie entirely within
  guardrails is still made: rules say what a token may ask for, guardrails what nobody gets, and a
  guardrail removed later shouldn't need every token made again.

### A bot's turn's grant

A roll code bot's turn reaches roll's platform with a grant of its own (docs/code/bots.md §5.14,
`crates/roll-access/src/turns.rs`): roll code mints it as the turn starts (`Access::mint_turn`),
its person's own (`user`), so the gate holds it within their session now as it does any person's
token, and within the grant that asked the turn (`asked_within`: a person's token or connection,
`rlt_`/`rlo_`): that grant, read as it is on every request, decides each request too and the weaker
wins, one that ended refuses (`Store::asked_within`), so a turn is never wider than what asked it
(an admin's narrow token gets no operator's reach through its turn), in what it's answered too: a
list holds only what that grant reads. A turn asked in person or by
the operator has none; one asked with a roll code token (`rlc_`) gets no grant at all. It's a
workload grant (out of the token list, the checkup and the caps, making no token,
asking for no access, changed only narrowed by roll code: `Store::narrow_turn`), it meets the
policy as any grant, and its secret has the MCP audience: it works through `/v1/mcp` only, never on
the API directly. While its `untrusted` mark is live, the flow guard holds every change it asks for
(`turns::FLOW_ACTS`: write, deploy, admin, delete) whatever the policy's `flow_guard_acts`, and making
an org always asks its person (`turns::ASKS`). Its answers never hold a credential, whatever it may reveal: the gate replaces every credential
field the catalogue names with `"<held by roll: use apps_link>"` (`redact::HELD`), so a bot reaches
a credential only by lending it to a service (`reveal` on a link). It also records its turn's space (a workspace
namespace, `grants.space`): a change it'd make outside it asks, its summary starting `other space
(<namespace>): ` (`Access::turn_crossing`). Its secret goes when the turn ends
(`Store::retire_turn`); the grant itself stays, unusable, while a person's approval of it still
waits, and the same person's next turn in that conversation takes those approvals over
(`Store::rebind_turn`, never another person's grant's). roll code hears of grants through `turns::GrantEvents`: an approval made
(a card in the bot's chat), decided (the card follows), a create's new resource (a receipt), a flow
guard mark (the turn's roll code token marked the same). A refusal of a person's token on a product
that isn't open to members names the product (`"storage isn't open to members on this roll yet … An
admin of this roll can do this for you"`, `product` in the body), so an agent can pass it on.

## Grants outside a request

A product that acts later on a grant's behalf (secrets' syncs push with their creator's access)
looks the grant up when it acts, through `roll_auth::Grants` (rolld gives it roll-access): the
grant as it is then, `None` once it's revoked, expired or gone, and `Grant::allows` for what it may
do. Never cache it.

## Approvals

An `ask` outcome creates an approval and holds the request:

```ts
type Approval = {
  id: string;            // apr_…
  grant_id: string; grant_name: string;
  product: Product; action: Action; resource: string | null;
  method: string; route: string; path: string;
  query?: string;        // the request's query string (without ?), bound to the approval as the path is; the card shows it
  carries?: { says: string; value?: string }[]; // the headers that change what it does, bound to it too (below)
  summary: string;       // "DELETE /v1/projects/{id}: drop Postgres project acme-db"
  args: Json;            // the body, secrets redacted
  tool?: string;         // the MCP tool that made the call
  state: "pending" | "approved" | "denied" | "expired" | "used";
  created_at: number; decided_at: number | null; decided_by: string | null;
  expires_at: number;    // pending: created_at + the policy's wait (10 minutes by default); decided: 10 minutes after
  flow?: string;         // the flow guard asked, and why (docs/mcp.md, "Flow guard")
  fresh_factor_required?: true;               // pending: approving takes a fresh passkey or code ("A fresh second factor")
  fresh_factors?: Record<string, "passkey" | "totp">; // the factor each approver proved, never a code
  asked_because?: AskedBecause;               // why it asked ("Who is told, and why it asked")
};
```

- An approval is bound to the method, path and body, to what the request is about, and to the
  headers that change it (`X-Roll-Account`, `X-Roll-Project`, `X-Roll-User`, `X-Roll-Agent`, a
  deploy's `X-Roll-Override`, and every other one it tells).
- It tells those headers (`carries`, and the `summary`): in words where roll has them ("in the
  storage account media", also when that's the default one and the request names it; "goes past the
  deploy freeze and the environment's approvals"), else as `sent with <header>` and its value, a
  secret as `[redacted]`. Only headers that can't change what a call does are left out, by name
  (`crates/roll-access/src/carries.rs`: what clients, proxies and roll's nodes add, tracing, and
  `Idempotency-Key`, except as an event's id), so a retry never needs a new yes for one of those. A
  client that sends another one with a new value at each try is asked again. A chat card shows no value: such a request is approved on the approvals page
  or in the terminal.
- The request waits up to 55 seconds for a decision. Approved, it runs exactly as sent and its answer
  is the request's answer. Denied, it gets `403 {"code": "denied"}`.
- Still pending after the wait, it gets `403 {"code": "approval_pending", "approval": "apr_…",
  "url": …}`. Sending the same request again (with `X-Roll-Approval: apr_…`, or without: the gate
  finds the grant's approval for exactly that request) waits again, is refused with the person's
  reason if they denied it (for the approval's ten minutes, rather than asking them again), or runs it
  once approved. An approval runs one request: the one whose method, path and body hash it holds.
  It can't be reused.
- A token's waiting reads and writes (two or more, none with a body to review) can be approved
  together from the header's waiting list, each once; delete, deploy, reveal and admin are
  approved one by one.
- The person decides on the dashboard (a notification in the header, and the list under
  `/dashboard/access/approvals`), with `roll mcp approvals` / `roll mcp approve <id>`, or through the
  API. Only the operator (or an admin) decides, and a person decides their own tokens' requests
  unless the policy asks for someone else ("Two-person approvals"). A grant never approves its own request, not even with `admin` on
  `access`.
- A product's second pair of eyes is a person's too: a catalogue row marked `session_only` (roll
  secrets' change-request review, an environment's protection and approvers, a folder's policy) is
  decided only from a person's signed-in session. So is a person's own membership: leaving a
  project or an org, and showing an org on their profile (`…/members/me`), are `read` rows (any
  member, whatever their role) and `session_only`, because a `read` row alone let a token narrowed
  to reading (CI's, a read-only MCP connection) take its person out (decided 2026-12-12). roll secrets asks the same of applying or rolling
  back without approval (`bypass`, a body field, so it decides it itself), and of a restore that
  sets protection, folder policies or break-glass, a break-glass list, an environment's rename,
  a protected folder's imports and sharing a protected folder with another project (the routes'
  rows can't tell a protected folder from any other, and unsharing stays any admin's, so the
  product decides) and reopening someone else's rejected change request, in the functions
  that make each change, so every path to one asks it; review's `session_only` row is asked again
  in the product too. roll previews' sign-off (`POST /v1/previews/{id}/sign-off`) is one as well: a
  `reveal` row (whoever opens the project's previews), decided on the person's standing role and
  their signed-in session only, and previews asks again whether they're one of the people asked. roll bots' and goals' person's calls are too (docs/code/bots.md §4.2):
  approving a goal's plan, answering a bot's request, undoing a bot's action, a person's own
  plan for bots (`PUT …/bots/me`) and editing or confirming a bot's memory, asked again by roll code, which also refuses its own tokens
  there (an owner's `rlc_…`, an agent's, an automation's, a review app's); a bot's emergency stop
  stays any writer's, tokens too (stopping is the safe direction). Every token
  (their own, `roll login`'s `rlo_…`, an agent's, a workload's) gets 403 `needs_session` with the
  dashboard page to do it in (`url`, which `roll` prints); the operator's token is unchanged. A call
  through roll's MCP server is refused too, even on the person's own session: an agent would be
  acting through their open session.
- A person's own act in roll code (a comment on a change or an issue, a reaction, a star, following
  an owner, watching a repo's releases) is refused by roll code to a token with no person behind
  it (one the operator made), whatever its rules allow. Those rows are marked
  `refuses_without_person`, and the gate refuses such a token there first, with roll code's own
  403 (`not_a_person` and the same text), before roll's policy or the flow guard could ask anyone
  to approve a call that can't run (decided 2026-12-14, gap review 13). A person's own token is
  unchanged. `ROLL_ADMIN_TOKEN` isn't a grant, so the gate doesn't decide it; roll code refuses it
  as before. roll apps' recent queries in a Data tab (`…/template/history`, read and cleared) are
  a person's own the same way: marked so, refused by the gate first, and by roll apps with the
  same 403 for anyone else.
- An approval not decided in its wait expires: 10 minutes, or what the policy says
  (`approval_wait_minutes`, 1 to 1,440, as Stripe's confirmations wait a day for agents nobody is
  watching), or an approval rule covering the request (`wait_minutes`; the shortest of those that
  cover it). Once approved, it runs within 10 minutes, once. The approval is used (`used`) before
  the request is sent on, and it's never sent twice: when sending it fails after that (the node
  that owns what it names doesn't answer a forward, a product errors), roll doesn't send it again,
  since a request must never run twice; the request answers its error, and the person approves
  again (sending the request again asks again). Decided 2026-12-05 (gap review 6). The product sees that one request
  allowed: its grant carries the approval's rule (its action on its one resource, where it was), so
  a product that asks the grant again inside (roll secrets' reveal) lets it through, as it does a
  remembered approval's. Not for a route that answers per environment or index, nor a lend's (its
  rules go already). A share of a stored key (roll secrets' `POST …/shares` with `from`) is
  decided where its body says the key is (`from.environment`, `from.path`), so it asks, or is
  refused, as any reveal there would be, and the approved rule names that environment and folder.
  One without `from` is the project's. A lease's renewal (`…/leases/{id}/renew`) names no
  environment the gate can read (the lease's is roll secrets'), so its approved rule names none
  either: for that one request it reaches the project in every environment, and roll secrets asks
  the grant again in the lease's own.
- MCP tools hold the call open the same way, with keep-alive events, and return the pending
  approval as a result the agent can wait on (`access_wait_approval`).
- The flow guard asks too (docs/mcp.md, "Flow guard"): an agent's call the rules allow, that sends
  data out (including a request whose text lands somewhere anyone reads: a catalogue row's `lands`,
  such as a bot session on a public repo's issue, a public bot's role, a status page's incident,
  a notification's recipients, an object in a public bucket, a presigned GET link, an
  environment's own snippets or error and maintenance pages, or a preview's change on a public
  repo; one whose body makes a repo, a bot or a bucket public, `publishes`; and a write to a repo
  that's public or whose writes leave roll), from a token that read outside text and private data in the last hour, or that needs
  one of the policy's `flow_guard_acts` (`delete` by default), from a token that read outside text
  in the last hour. Its approval
  has `flow` (why), its summary starts "flow guard:", and the audit row's decision is
  `ask (flow guard)`. Its approval is bound to the call (the tool and its arguments, not only the
  request), so another tool or other arguments can't spend it. Approving lets that same call (tool,
  arguments and resource) through for the hour, and nothing else; it can't be remembered as a rule
  (the rules allow it already).
- With the policy's `unusual: "ask"`, a request that's unusual for its token asks too ("Unusual
  behaviour"): its approval has `unusual` (why), its summary starts "unusual:", and the audit row's
  decision is `ask (unusual)`. Approving lets the same through for the rest of the day; it can't be
  remembered either.

### Who is told, and why it asked

A new approval reaches someone who can decide it, and says why it asked, as Teleport's access
requests name their reviewers and AWS's policy simulator names the statement that matched.

```ts
type AskedBecause = {
  kind:
    | "rule"            // one of the token's rules says ask
    | "ask_otherwise"   // no rule allows it, and the token asks for anything else
    | "agents_ask"      // the policy's agents_ask: an agent's call its token allows
    | "over_quota"      // the rule that allowed it used its daily quota ("Quotas")
    | "flow_guard"      // docs/mcp.md, "Flow guard"
    | "unusual"         // unusual for its token, which the policy asks about under the policy's `unusual: ask` ("Unusual behaviour")
    | "access_request"  // the token asked for one more rule for a while ("Access requests")
    | "client_changed"  // a connection's client changed ("When a client changes")
    | "elevation";      // a person asked for a role ("Time-boxed elevation for people")
  rule?: Decided;       // the rule that asked, or allowed what the policy then asked about ("Which rule decided")
};
```

- **Who is mailed** (`roll_access::deciders`), once it's asked, in the background:
  - With no two-person rule covering it: the token's person, who decides their own token's. A
    token with no person (the operator's, a workload's, a machine client's) mails roll's admin
    accounts instead: they act as the operator, who decides it.
  - With two-person rules ("Two-person approvals"): each rule's named approvers that are people
    (`usr_…`), and the admin accounts for a rule that names nobody (it counts them). Never the
    person whose token asked: they never count. `operator` and chat approvers have no mailbox;
    a chat card reaches the chat ones ("Approvals in chat").
  - At most 20 people, as an elevation's approvers. One mail per token per person every ten
    minutes, within each person's 20 an hour ("Users' own tokens"); a disabled person hears
    nothing. Elevations mail their own approvers, and a client's change its own person.
- **Why it asked** is kept on the approval when it's made (`asked_because`): the approvals page's
  card and the header's waiting list say "Asked because …", the card naming the rule after
  sign-in; `GET /v1/access/approvals` answers it; `roll mcp approvals` prints it. Approvals made
  before roll kept it have none. Two-person rules and a fresh second factor never make a request
  ask: they're what deciding it takes, shown beside it (`gates`, `fresh_factor_required`).
  A request that's unusual for its token under the policy's `unusual: ask` ("Unusual behaviour")
  is `unusual`; when the flow guard also holds it, the flow guard is named. For `agents_ask` and
  `over_quota` the rule named is the one that allowed the request (the policy or the quota then
  asked), and the card says so ("Allowed by the token's rule 1: …").

Decided 2026-12-04:

- **The mail names the token, the product, the action and why it asked in fixed words, never the
  resource, the arguments or the rule.** A request can name anything and a rule's text is anyone's,
  while mail from roll is trusted ("A mail holds roll's words"). The card shows them after sign-in.
- **Deciding stays in a signed-in session (D19).** The mail has the approvals page's link, never an
  approve button or a one-click token: a forwarded or scanned mail decides nothing, and a fresh
  second factor, where one is needed, is asked on the page.
- **Admins are the fallback only when nobody else can decide** (a token with no person and no
  two-person rule, or a rule naming nobody). They aren't mailed about every approval: mail they get
  for others' tokens would teach them to ignore roll's mail.

### Ask for anything else

A token can be made so that what its rules don't allow asks a person instead of being refused
(`ask_otherwise`; the builder's and the consent screen's "Ask me for anything else", `roll token
create --ask-otherwise`), as Claude Code asks before anything it isn't allowed to do. Start an agent
read-only, and approve what it asks for once, for a while or always (below): the token grows with
what a person said yes to.

- It's still refused, never asked: the operator's routes (no row in the catalogue), a request from
  the wrong address, a revoked or idle token, and moving a resource between projects.
- `tools/list` shows such a token every tool of the products that are on.
- Only a token that asks may make one that does.

### Parked asks

A bot's ask (any bot turn's: a routine's with no one watching, docs/code/bots.md §5.12, or a
chat's whose person may have walked away, §5.14 "Parked steps") waits longer than a person's, and
doesn't hold the call. The bot parks that step and goes on; its person may be asleep, not ignoring
it. Its grant parks (`grants.parks`). Only roll sets it, in process, when it mints a turn's grant
(`Store::set_parks`); no request or token body can.

- **The call isn't held.** It answers `approval_pending` at once instead of waiting
  `approval_wait` (55 s) for a decision. A bot that has nothing else left and a person watching
  waits with `access_wait_approval` (`GET /v1/access/approvals/{id}?wait=`), which is unchanged.
- **It waits a day** (`flow::PARKED_WAIT_MS`), not the default 10 minutes: a nightly routine's
  ask is answered the next working day, and it never outlives the routine's next nightly run,
  which asks again with what it reads then. A shorter wait the admin set still decides: an
  approval rule covering the request with its own `wait_minutes` (`Policy::covering_wait_ms`), or
  the policy's `approval_wait_minutes`. An admin who said an ask lapses in 5 minutes meant it.
- **Once approved, it runs within an hour** (`flow::PARKED_RUN_MS`), not 10 minutes. The agent
  isn't waiting on the call: roll queues a carry-on turn in the same write that answers the card,
  and it usually starts within seconds. The hour covers a home briefly offline, or a turn of the
  same plan ahead of it. Past that the yes is stale, and the call asks again.
- Everything else is an approval like any other: the same request hash, the same one use, the
  same audit. Denied is denied.

### Remembered approvals

Approving can also allow what's asked again, as Claude Code's and Cursor's "allow for this
session" or "always" do (`POST …/approve {remember: "1h" | "8h" | "1d" | "7d" | "30d" | "always"}`, the approvals
page's "Once ▾", `roll mcp approve --remember 1h`):

- It allows the request's action on its one resource (`{product, resources: [{id}], actions:
  {<action>: "allow"}}`); nothing broader. It keeps the environment and folder the request was about (an
  approval in development never reaches production) and belongs to the grant that asked: another
  client the person approved doesn't inherit it, and it ends with that grant. A week or 30 days
  suits a developer's own CLI (`roll run` in development asks once). A request about the product as a whole or about
  something new ("new in a project") can only be approved once.
- For a while, the rule is the grant's `temporary`: it lapses by itself, and decisions read the
  grant's rules plus the live temporary ones. For good, it's added to the grant's `rules`, and the
  operator's token policy applies.
- A while never becomes for good: a token makes tokens covered by its own rules only, never by
  what it's allowed for now.
- Each rule for a while names the approval that allowed it. The operator takes it back before it
  lapses from the token's page or `roll token take-back <id> <approval>`
  (`DELETE /v1/access/tokens/{id}/temporary/{approval}`), and with it
  the approval when its request hasn't used it (the rule may have run that request instead).

### Two-person approvals

What matters most can need more than one approver, and named ones, as Teleport's access requests,
Vault's control groups, Infisical's approval policies and GitHub's required reviewers do. The
policy's `approval_rules` (`PUT /v1/access/policy`, `roll access policy --approval-rule
secrets:reveal@production=2`, the overview's "Require several approvers…"):

```json
{ "approval_rules": [
  { "product": "secrets", "actions": ["reveal"], "environments": ["production"], "approvals": 2 },
  { "product": "postgres", "actions": ["delete"], "approvals": 1, "approvers": ["usr_ana", "usr_ben"] }
] }
```

- Each rule covering a request is a gate it must pass: `approvals` (1–10) from its `approvers`.
  Left-out `actions` or `environments` mean all; a request about no one environment is covered
  (the stricter reading). The names match roll secrets' protected environments, whose change
  requests count approvals the same way.
- A header or a field that makes a request `admin` doesn't take away what it was: a deploy with
  `X-Roll-Override: 1`, an environment's change that lifts or shortens a freeze, or a landing with
  `bypass` needs `admin` and `deploy` (or `write` outside production), so a rule, a guardrail or
  `agents_ask` about deploys holds it too. Stopping deploys is never harder than `admin`: a change that
  only sets a freeze, or makes one longer, isn't held as a deploy, whatever the policy says about them.
- **One yes for several actions.** One approval covers everything the request asks about: its own
  actions, a resource it links, a secret it hands over, the environment it copies from. It names
  each ("deploy and admin apps svc_…", "write apps svc_…, and reveal postgres prj_…"), in its
  `summary`, and as the exact rule for each beside the first (`also`, and `also_more` when there are
  several); a request that needs more than 50 others is refused (400 `asks_too_much`). Every rule
  covering any of them is a gate, and a person named in two counts for both. It waits as long as the
  shortest of those rules says, takes a fresh second factor when any of them does, and is approved
  once each time when a rule covers any. A yes is held to this again when it's used: one that names
  less than the request needs, or that fewer people gave, or gave without the factor it takes (asked
  or approved by an older server), asks again, or answers `approval_short` to a request that was
  waiting for it (also when the token's rules or `agents_ask` came to ask about more meanwhile). What
  the policy has agents ask about first (`agents_ask`) is named with the rest, also what they link,
  lend or copy. The product is told all of it for that one request, on whichever node it runs: roll
  secrets asks the grant again about every environment it copies from.
- A body that deletes as well as writes needs both the same way: a bulk with one deleting line among
  others, an update by query with a script, a retention change of a stream, a topic or an index, a
  Redis script, CQL that inserts and drops. One that only deletes needs `delete` alone.
- Who counts: with `approvers` left out, the people the operator chose: roll's admin accounts, and
  the accounts the operator linked to chat approvers ("Approvals in chat"), while they can sign in;
  never any other signed-in person, who may be another tenant's. One function decides it for a
  token's approval and a person's elevation alike (`Access::rule_counts`). With no accounts, a rule must name its approvers
  (`operator`): the policy refuses one that doesn't. The operator's token (`operator`) and chat approvers
  (`slack:U…`) count only where a rule names them: anyone may hold the token, and a chat id isn't
  tied to an account, so one human could otherwise count twice, or approve their own token's
  request from chat. A chat approver the operator linked to their account ("Approvals in chat")
  is that person, and counts as them.
- A person named in `approvers` sees and decides the approvals naming them, admin or not, and is
  mailed when one is asked ("Who is told, and why it asked").
- An approver counts once; the person whose token asked never counts (as a change request's author
  can't approve it). A token made with the operator's token has no person: the operator approving
  its requests is the usual one-operator setup, so name people where that matters.
- Approving adds to `approved_by`. The approval stays `pending` until every gate has its approvals
  (`gates: [{approvals, approvers?, approved}]` on a pending approval, from the policy as it is
  then); the request waits on as before, and runs once. Anyone who may decide can deny it.
  Approvals are counted before the write and the write lands only if `approved_by` hasn't moved
  since; if it has (two approvers at once), it's counted again. One path does it for a token's
  approval and a person's elevation alike, so two simultaneous approvals never leave it pending.
- Such a request is approved once: never remembered, since a rule for a while would let the next
  ones through with fewer people. A rule remembered for a while before a gate covered it asks
  again, and an approval approved before a gate came (one the same request would run with) asks
  again too. Gates are about what asks: a token's own rules that allow outright don't ask.
- The approvals page and chat cards say who has approved and how many more are needed, and the
  product hears everyone who approved (`Approved.by`).

### A fresh second factor

Approving what matters most takes a fresh proof from the person approving, bound to that one
approval, as Teleport's per-session MFA does for its access requests: a stolen session cookie or
chat account alone can't approve it.

- **Which:** an `ask` (or an access request) for `delete`, `deploy`, `reveal` or `admin` in a
  protected environment. Protected is what the product says now (roll secrets' environments,
  search's protected clusters): an environment it can't say about, or a request naming no resource
  or environment (it reaches every one), counts as protected; a product with no protected
  environments has none. The approval says so while it's pending (`fresh_factor_required: true`).
  Elevations are decided by their own policy ("Time-boxed elevation for people").
- **How:** `POST /v1/access/approvals/{id}/factor` (whoever may decide it) answers
  `{"factor": "passkey", "passkey": {id, publicKey}}`, a WebAuthn challenge derived from the
  approval's id and the hash of the request it decides (SHA-256 of both and a random nonce), or
  `{"factor": "totp"}` for a person with no passkey, or 403 `no_second_factor` for one with neither
  ("add one on your account's security page"). Then `POST …/approve {"proof": {"passkey": {id,
  credential}}}` or `{"proof": {"totp": "123456"}}` (with `remember` as ever). Without one it's 403
  `fresh_factor_required`, naming the approvals page; a proof that doesn't hold is 403
  `fresh_factor_refused` and decides nothing. Under two-person rules each approver proves their own.
- The approval keeps which factor each approver proved (`fresh_factors: {"usr_…": "passkey" |
  "totp"}`), and the audit row of the approve says `fresh_factor: passkey|totp`, never a code.
- The approvals page asks for the passkey (or the code) when Approve is pressed; the header's list
  sends such a request to that page.

Decided 2026-12-03, each the safest option (`roll_auth::roles::decisions::FRESH_FACTOR_*`):

- **Exactly those four actions, in protected environments** (`FRESH_FACTOR_ACTIONS`): they
  destroy, ship, expose a credential or change who may do what, where it counts; asking for the
  rest would train people to approve without reading.
- **The operator's token never approves one:** a token has no person to prove a factor. Its 403
  names the dashboard's page. `roll mcp approve` uses a token (a person's own token never decides
  a request), so it can't either: it prints that refusal. It doesn't take a code on stdin, since
  the token it runs with isn't a person's.
- **Admins too:** roll's admin accounts prove one; being the operator doesn't skip it.
- **A passkey when they have one, else TOTP:** a passkey can't be phished, a code can, so someone
  with a passkey uses it. A recovery code never approves (it's for getting back in), and an email
  code doesn't either (a stolen mailbox is what it would stand against).
- **Proof lifetime:** a passkey challenge is good for its one approval, used once, for 5 minutes
  (`FRESH_FACTOR_TTL_MS`); a TOTP code is checked when approving, its step used once (accounts'
  last step, on every node), counting against accounts' limit of wrong codes.
- **Bound to its own approval:** a proof for one approval never decides another. A remembered
  rule (`remember`) applies, set by the approval that had the proof: the requests it lets through
  later ask nobody, so remembering stays the approver's informed choice.
- **Not from chat** (`FRESH_FACTOR_FROM_CHAT`): a Slack or Discord button for such an approval
  decides nothing and answers, to the person who pressed it only, with the approvals page's link
  ("Approvals in chat"). Other approvals are decided there as before. GitHub carries no access
  approvals.

### Access requests

A token can ask up front for one more rule for a while, saying why, as Teleport's access requests
and Entra's Privileged Identity Management do: an agent that knows it will need to drop a scratch
database asks once, rather than being refused or asking at every call.

- `POST /v1/access/requests {product, action, resource?, environment?, path?, index?, for, reason}`
  with the token itself (`access_request_access` over MCP; `roll token request --product … --allow …
  --for 1h --reason … --wait` with `ROLL_TOKEN`, which waits for the decision); `for` is `15m`, `1h`, `8h` or `1d`
  (a whole environment's secrets, no folder or `/`, 8 hours at most: a folder's rule reaches every
  folder under it, as for a remembered approval), and
  `reason` (up to 500 characters) is what the person reads. It answers `202` with the pending
  approval (method `GRANT`, `args: {for, reason}`); the same request again is the one waiting.
  Only a token asks, never the operator or a person (they change rules directly), and only one made
  to involve people (with "ask for anything else" or a rule that asks), as only a token that asks
  may make one that does; a workload's token, which is fixed, never does. A refusal says what the
  token could ask for (`request`, beside `widen`) only when it may. Nothing on `access` (tokens and approvals) is ever asked for:
  a token that could manage tokens could widen itself past any approval.
- The person reads its whole reach: "every postgres resource in every environment" when it names
  none.
- It's decided like any approval: on the approvals page, from chat or the CLI, under the policy's
  approval rules ("Two-person approvals"). Approved (in the same write, however it's decided), it's the rule it asked for (one action, on that
  resource or the product's every one, only where it named), until `for` from the approval, in the
  token's `temporary` rules, named by the approval (taken back like any). It can't be remembered
  for longer. What two people approved under a gate is marked so (`gated`): that gate doesn't
  make it ask again. A read-only token's rules for a while that a gate covers just don't apply.
- Nothing runs when it's approved: the agent waits with `access_wait_approval`, then goes on.

### Time-boxed elevation for people

A person asks for a role on one of their projects, or one environment of it, for a while, with a
reason (docs/members-v1-1.md, "Time-boxed elevation"; D13 to D17 as option (a)). It's an approval,
not a second system:

- `POST /v1/access/elevations {project, role, environment?, for, reason}` with the person's
  session, or a token of theirs (an agent's `access_request` tool): `202` with the `Elevation`.
  A session's ask is `pending`. A token's is named on it (`via`, "asked through their token …")
  and starts `unconfirmed` (`TOKEN_ELEVATION_ASKS_NEED_THE_PERSON`): invisible to approvers,
  unmailed and not approvable (404) until its person confirms it with their own session (`POST
  /v1/access/elevations/{id}/confirm`, the answer's `confirm_url`; a token is refused), and it
  lapses after 15 minutes. A person holds at most 2 unconfirmed asks, which don't count toward the
  5 below, and a session's ask is never merged into one: it's its own request. Why: D19 lets an elevation reach `roll login`'s connection, which agents
  often run on. The operator's tokens are refused.
  `role` is `developer` or `admin` (never `owner`); `for` is `15m`, `1h`, `4h`, `8h` or `1d`, within
  the project's policy (`GET`/`PUT /v1/workspace/projects/{id}/elevation-policy`, docs/workspace.md).
  403 `elevation_off` while the policy is off (D13); 404 for a project they aren't in; 409 `limit`
  past 5 pending or active; the same ask again is the one waiting. Its approval has method
  `ELEVATE`, grant `session:<usr_…>` (the person, not one session), and waits 24 hours.
- Its gates: the project's policy (`approvals`, or `protected_approvals` when the environment is
  protected, names none, or isn't known), from its approvers as they are now (`role:admin` and
  `role:owner` by their standing role, direct or a group's; `group:grp_…` its members; `usr_…`),
  plus roll's admin accounts (D15); then each `approval_rules` entry covering anything it gives.
  Such an entry that names no approvers counts the accounts the operator linked to chat approvers
  too ("Who counts" above), in every project it covers: linking one who isn't roll's admin lets them
  approve those elevations everywhere, which is the operator's choice to make.
  The requester never counts (403 `own_request`), nor the operator's token (403 `not_approver`),
  nor a token (403). Each approval is counted again when the next one lands: an approver demoted
  meanwhile stops counting. It can't be remembered (400).
- Approved, an `elevations` row is written in the same write, and every request after builds the
  session grant with its rules (the role's product rules in that environment or all of them, never
  a workspace rule) until `until` (`for` from the approval): read on every request, never cached,
  lapsing on every node with nothing to revoke. A request only it allowed carries
  `Approved {id, by, until}`, and its audit row names it (`rule.kind: "elevation"`, `approval`).
  A guardrail refuses it as any rule.
- **Who it reaches (D19):** the person's sessions and `roll login`'s connection (OAuth client
  `roll-cli`), within its rules. Any other token of theirs (`rlt_…`, another `rlo_…` client, an
  agent's) acts within their standing rules: `/v1/access/check`, roll MCP's tool listing and roll
  secrets' `Within` (`Grants::try_within`) all read the same. An agent that needs more asks with
  its own access request.
- **Asking from a refusal.** A person's session, or `roll login`'s connection, refused on a member
  product of a project whose policy is on and where they're a member gets `request: {project, role,
  action, environments, url}` on the 403: the weakest role the policy lets them ask for whose rules
  would allow it, and the dashboard's request sheet filled in. The dashboard offers it on any
  refusal and the CLI prints `roll access request …`. Never for the operator, an admin account, an
  agent's call through roll's MCP server, or a token an elevation wouldn't reach (D19).
- Its approvers are mailed when it's asked (at most 20, never its requester; a link, never a
  button). What it issues ends by `until`: roll secrets' dynamic leases and one-time shares made
  under an approval with an end (an elevation, a remembered rule) are clamped to it, and a lease's
  renewal never goes past it. That's decided per check: a credential reached through a reference
  into another environment (`${production.KEY}` read from development) is clamped by the
  elevation that environment needed, and a `lease.issue` row names it. Each start and end leaves an
  `elevation.start` / `elevation.end` row in the project's roll secrets chain, from a durable
  outbox (`Access::on_elevation`): a node claims a row, and marks it told only after its hooks
  succeed; a claim older than 5 minutes is retaken, and the chain skips a row it already has. An
  end also re-checks what the person made.
- Who sees and decides one: its requester, the people who count for one of its gates while it's
  pending (a roll rule naming no approvers: admin accounts, above), those who approved it, and the
  project's standing admins. Anyone else, another tenant included, gets 404 on its list, read,
  approve, deny and end. A live one is ended by its requester, a standing admin or the operator.
  Approvals are counted and the elevation started in one write over the approvals as they were
  read: one landing in between has the count taken again. A `group:grp_…` approver is accepted only
  for a group the project gives a role, or one the admin naming it is in (D11's rule).
- **It does the work, never decides for others (D16).** Rows marked standing in the catalogue
  (a change request's review, planting decoys, previews' accepts and `approve`, the elevation
  policy, an environment's protection and approvers, a folder's policy, lifting a folder's freeze)
  are decided by the person's standing rules alone; roll secrets' bypass, `role:`
  approvers and decoys ask `Grants::try_standing`, as do the changes it decides by their body (a
  restore that sets protection, folder policies or break-glass, a break-glass list, an
  environment's rename: rules name environments by slug, sharing a folder with another project:
  every reader of the other side reads it); members, invites and groups are
  workspace rules, which an elevation never has.
- `GET /v1/access/elevations?project=&state=&mine=1` (their own, plus what they may decide; the
  operator every one), `GET …/{id}`, and `DELETE …/{id} {why?}` to end it early (its requester,
  with their session or a token: ending only narrows; anyone who may decide it; a standing admin of
  the project; the operator). Pending, `DELETE` withdraws it. 409 `ended` once it's over.
- roll's audit log has `elevation.ask`, `.approve` (each approver), `.deny`, `.start`, `.end` (with
  why) and `.expire` (a sweep every minute; one whose person left the project is ended there too,
  though the grant dropped it at once).

### What a product is told about an approval

A request that runs because of an approval carries `roll_auth::Approved {id, by, until}` beside its
`Grant` (`by`: who approved it, in order), so the product's own audit can say "revealed by token X, approved by Y" (roll secrets'
audit and timeline do). `until` is `None` when the approval let this one request run, and when a
rule remembered for a while allowed it, it's when that rule lapses (the longest-lasting one that
covers it). A rule remembered for good is one of the grant's rules, so it names no approval; its
change is in the access audit. The gate's own audit row names the approval either way. Only the
node that decided sets it: a request forwarded to an owner after the decision doesn't carry it.

### Approvals in chat

Approvals can also go to a Slack or Discord channel, through roll code's chat ops
(docs/code/chatops.md) and its install's bot, rather than a second integration:

- The operator picks an install, a channel and the people who may decide there
  (`PUT /v1/access/notify {"chat": {"install": "chi_…", "channel": "C…", "approvers": ["U…"]}}`,
  `roll mcp notify --install … --channel … --approver …`, or the approvals page). Each new approval is posted there as a card:
  who asks to do what, what would run (route, tool, arguments redacted), and the link. When it's
  decided, anywhere, the card is edited to say who decided what, and loses its buttons.
- **Approve is on a card only when the card shows all that decides it**: who asks, to do what, to
  which thing, where, what the request sends, and for a guard's ask why it asks and what a yes lets
  through after it. A title that's too long is shortened (its start and its end stay) and said whole
  below it. What the card can't show, or doesn't (a value kept as its length, a query string, a
  header's value, more than fits), leaves only Deny and the approvals page's link. Whatever the card showed when it was
  posted, a press for such a request is refused with the link (`roll_access::partial`).
- A press arrives like every chat action (verified, recorded once by its id, handled by a worker;
  `code-control/src/chatops/access.rs`). roll-access decides it only when it came from the install
  approvals go to and from one of the approvers: not whoever else can see the channel (a Slack
  Connect guest, an install open to anyone), and not the install's member list, which the roll
  code owner manages rather than the operator. Anyone else is told so. An approval that takes a
  fresh second factor ("A fresh second factor") is never approved from chat, and nor is an access
  request or an elevation whose rules take step-up ("Step-up": a press confirms no recent sign-in):
  the press is answered, to whoever pressed, with the approvals page's link (denying still works). `decided_by` is the
  person (`slack:U123`, `discord:123…`), or the roll account the operator linked them to
  (`"people": {"U123": "usr_…"}`, `--approver U123=usr_…`, `U123=usr_…` on the approvals page):
  a linked approver decides as that person, so they count toward the policy's approval rules
  ("Two-person approvals") and never for their own token's request.
- Once a day, the live tokens that expire within a week are posted there too (`expiry_digest`,
  from the hourly maintenance loop; one node posts it, the day claimed in the store).
- Posting is best effort: an approval lives in roll (the dashboard, the API, `roll mcp approvals`);
  chat is one more place to decide it.
- Nothing about an approval's binding changes: it still runs exactly the request it was asked
  for, once, within ten minutes of the decision.

## Audit

Every request made with a grant, every MCP tool call by anyone, every request of a signed-in
person that changes something, every change to tokens and access made from a session or with the
operator's token, and every event a product records itself writes one audit row:

```ts
type AuditEvent = {
  id: string; at: number;
  grant_id: string | null; grant_name: string | null; // null: the operator; a change's: the token it's about
  source: "api" | "mcp" | "session" | "product" | "access" | "leak" | "workload" | "accounts" | "gateway";
  tool: string | null;
  method: string; route: string;      // the route pattern, never the path
  product: Product | null; action: Action | null; resource: string | null;
  decision: string;                    // a request's "allow" | "deny" | "ask"; a change's name
  approval: string | null;
  status: number;                      // the HTTP status the call ended with
  args: Json | null;                   // MCP arguments, redacted
  ip: string | null;
  duration_ms: number;
  client?: string;                     // what made it, as it says: an MCP client's name and version
                                       // (from initialize, carried in the session id), else its
                                       // User-Agent; one line, at most 120 characters
  user?: string;                       // the person who did it (usr_…), when a person did
  connection?: string;                 // the MCP connection that made it (conn_…), on MCP calls
  rule?: Decided;                      // the rule that allowed or asked a request ("Which rule decided")
  outcome?: string;                    // how the request ended, when `status` doesn't say (below)
  seq?: number; hash?: string;         // its place in the chain and its hash ("Tamper evidence")
  digest?: string;                     // a digest row's signed digest (JWS)
};
```

- **How it ended** (`outcome`): roll's own short code, when the HTTP status isn't the whole answer. A
  tool of an upstream MCP server that answered an error is `status: 200` and `outcome:
  "tool_error"`, and a call the gateway refused says roll's code for why (`upstream_rate_limited`,
  `hook_denied`, …). Never the upstream's own code or its text. Left out when the status says it all and on
  rows from before it. It's the CSV export's last column. It's under the row's hash, so every server
  has to know it before one writes it: a server from before it hands such a row out without it but
  with its hash, and that copy (a sink's, an export's) never verifies, though the log itself does.
  That's why the release that added the column wrote none: run that one on every server, read regions
  too, before this one. Going back to a release from before the column does the same.
- **Which rule decided** (`rule`, as GCP's Policy Troubleshooter and AWS's policy simulator name
  the statement that matched): a request's `allow` or `ask` names the rule that gave it, so
  "why could this token do that?" has an answer and a token is tightened knowing which rule
  each request used.

  ```ts
  type Decided =
    | { kind: "rule"; index: number; hash: string; text: Rule } // the token's rule `index` (from 0);
                                                                 // `hash`: its rules then (12 hex digits
                                                                 // of their JSON's SHA-256)
    | { kind: "temporary"; approval?: string; text: Rule }      // a rule an approval allowed for a while
    | { kind: "session"; text: Rule }                            // a person's session: their role in the
                                                                 // project `text` names, or what they own
    | { kind: "ask_otherwise" }                                  // no rule: the token asks for the rest
    | { kind: "over_quota"; action: Action; quota: number;       // the rule's daily quota was spent, so it
        used: number; grant?: string; rule: Decided }            // asked ("Quotas"; grant: an ancestor's)
    | { kind: "unmet"; unmet: Unmet[]; rule?: Decided };         // a rule `within` a constraint set would
                                                                 // have decided, but the call's arguments
                                                                 // missed the set: `rule` is what decided
                                                                 // instead (none for a denial)
  type Unmet = { tool: string; set: string; argument?: string;  // the set's first failed constraint, as
    constraint?: object; failed: "missing" | "wrong_type"        // the operator wrote it; never the value
      | "given" | "outside" | "no_such_set" };
  ```

  - **How it's found:** the evaluator finds it as it decides (`Scope::decide`: the first rule
    whose effect is the outcome), never by deciding again; a denial has none, because no rule
    refuses, unless a call's arguments missed the constraint set of a rule that would have allowed
    or asked (`unmet` with no `rule`: docs/mcp.md, "Argument constraints"). `unmet` lists only the
    rules within a set that would have decided more permissively, each set once; a guardrail's
    refusal (`never`) names the set an entry `outside` one found unmet as its own `unmet`. A request that needs several actions names the rule of the action its row is about
    (the weakest), and each second check (a copy's or a link's `reveal`) names its own.
  - **Its rule, as it was:** `text` is the rule itself, so a row still says what allowed it after
    the token changes; a `hash` other than the one its rules have now says they've changed since.
    A read-only secret's rules are narrowed to reading, and `index` and `hash` are still the
    stored rules'.
  - **An ask the policy adds** (agents always ask) names the rule that allowed it; the row's
    `approval` is the person who said yes. A pending approval's `ask` row names the rule that
    asked, and the approval keeps it (`asked_because`).
  - It's in `GET /v1/access/audit` (and `access_audit_log`'s rows), sinks, the CSV export's `rule`
    column (as JSON), the audit page's row detail, and `/check`'s answer. Rows from before it
    existed have none.

- **One agent session's rows** (`connection`, as Cloudflare's MCP portal logs and Kong's MCP
  traces group calls per client session): every row an MCP connection's calls write carries
  its id, so "what did this agent do in that session" is `?connection=conn_…` (the audit page:
  a row's "this session's actions"; `access_audit_log`'s `connection`; `roll access audit
  --connection`). That covers the gate's row for each tool call (an upstream server's tool's
  through the gateway too), the operator's calls, a refused credential, products' own events
  for those calls (`roll_auth::Actor::connection`) and MCP Events subscriptions. Two sessions of
  one token have two ids, and a person's dashboard changes (`session` rows) have none, so their
  agent's calls stand apart from them.
  - **Where it comes from:** `initialize` mints it into the `Mcp-Session-Id` it answers
    (docs/mcp.md, "Sessions"), and each later request on that session carries it back. A
    request on no session (a 2026-07-28 request, which the protocol gives none, or a client that
    keeps none) gets one of its own: its rows are one group.
  - **What it is:** a random label (`conn_` and 16 base-32 characters), not a secret and never a
    token: knowing it lets nobody do anything. The client sends it back, so, like `client`, it's
    what the client says: an agent could send another connection's id. A row still names its
    token, and the audit page's link filters by both.
  - Rows from before it existed have none (the column is added empty, as `user` was).

- **One row a tool call** (decided 2026-12-05, gap review 8): a token's MCP tool call is one row,
  its tool's. The gate's row for the HTTP request that carried it (`POST /v1/mcp`) isn't written
  for a request that is a single `tools/call`: the MCP server takes it (`roll_auth::EnvelopeRow`)
  and the gate's row of each route the call reaches stands for it, naming the tool. A call that
  reaches no route (a search of the tools, an unknown tool, a refusal on the connection, a missing
  argument asked for) is written by the MCP server under the id the gate named, as the gate would
  have written it (`allow`, 200, route `/v1/mcp`, `source: "mcp"`), with the tool and its
  arguments redacted. Every other request to `/v1/mcp` (`initialize`, `tools/list`, a batch) keeps
  its row. Nothing already written changes: rows from before stay in the log, the hash chain and
  sinks as they are; the change is only which rows are written from then on.

- **Finding rows by time and by name:** `?since=` and `?before=` (unix ms) bound a range; the audit
  page has a day range (the viewer's own days: from the start of the first to the end of the
  last) and takes a token by its name and a person by their handle, name or email, resolved to
  their ids on the page from the lists the viewer may read (an id is taken as typed; a name that
  matches none, or several, says so and shows nothing rather than every row). `roll access audit
  --since`/`--before` take RFC 3339 or a date (UTC), and `access_audit_log` takes `since` and
  `before`.

- **A batch of messages** (`POST /v1/tasks/batch`) is one row, however many topics and queues it
  names: `args.names` has the first 50 of them, each once, and `args.more` how many more there were.
  One that's refused has the topic or queue that refused it as its `resource`. `?resource=` finds a
  message published on its own by its topic, never a batch that ran. This is a token's row: an
  admin's own request that went through says only that it published, a message or a batch, without
  the names, so a what-if can't tell which topics it was about.

- **A person's requests** (`source: "session"`): "who changed this?" has an answer for people as
  it has for tokens. Every request a signed-in person makes with a method other than GET, HEAD or
  OPTIONS is one row, allowed or refused, written by the gate:
  - **What it holds:** `user` (their `usr_…`), `grant_name` their handle (a row of theirs has no
    `grant_id`: a session isn't a token), `args.session` the session's public id (`ses_…`, never
    its cookie), the route pattern, the product, action and resource as the catalogue has them
    for tokens, the decision, the status the request ended with, the client's address, its
    User-Agent and the duration. Never a body, a query string or a header: `args` holds the
    session and only what a token's row holds for the same route (a pinned tool's name).
  - **Who decided it:** on a member product's route their memberships decide, and the row is
    that decision: `allow`, or `deny` with the 403 or 404 they were answered. Everywhere else
    the gate only watches (`roll_auth::Authorizer::witness`): an admin's request (it goes on as
    the operator's, and is still that person's row), roll code's and agents' routes, a person's
    own creates, and a route that isn't theirs (`deny`, 403). There `allow` means the gate let
    it through and `status` says how the product answered; the action is the route's by its
    method (one only a body decides is left out: no body is read), and the resource is the one
    the path names, resolved as a token's is, so `?resource=` finds both.
  - **One row a request:** a copy's or a link's second checks are a token's rows (what it used,
    to tighten it to), not a person's. A request sent on to the resource's owner node is logged
    by the node that took it; the owner writes none.
  - **What isn't one:** reads (a dashboard page is dozens of them; the cost is a row each).
    `/v1/accounts/*` (roll-accounts records every write there itself, sign-ins and sign-outs
    included: `source: "accounts"`, docs/accounts.md "Audit"). A change to tokens and access
    that worked (`source: "access"`, below; a refused or failed one is a `session` row). The MCP
    endpoint itself (each tool call is its row). A request stopped before it counts as theirs:
    no CSRF header, a network their company doesn't allow, a second factor still owed.
  - **The operator's token** (`ROLL_ADMIN_TOKEN`) is as before: its changes to tokens and
    access and its MCP tool calls are rows, its other requests aren't (it's one shared secret,
    not a person: give people accounts and automation tokens, and every change has a name).
  - A person's own token's requests are `api` or `mcp` rows as any token's, with `user` set, so
    `?user=usr_…` answers with everything they did, signed in or through a token of theirs.
- **Products' own events** (`source: "product"`): the gate knows a route; a product knows what
  it did (`cluster.delete`, `ip_allow.set`, `password.rotate`). A handler records it through
  its request:

  ```rust
  let audit = roll_auth::Audit::on(&ext); // the request's extensions
  // … do it …
  audit.record(roll_auth::ProductEvent::new("search", "cluster.delete").resource(&id).detail(json!({ "indices": 3 })));
  ```

  - **Who did it** is never the product's to say: `Audit::on` reads what the gate left in the
    request (`roll_auth::Actor`: the grant, the person and their session, the client's address,
    the approval that let it run), so an event can't be attributed to anyone else. A token's
    event has its `grant_id` and name; a person's has `user`, their handle and `args.session`;
    the operator's has neither.
  - **The event:** `product`, `action` (a word, `<thing>.<verb>`), `resource` (the product's
    id, what `?resource=` finds), the route pattern (the request's own unless the event names
    another), an outcome (done: `allow`, 200; `.refused()`: `deny`, 403; `.failed()`: `allow`,
    500) and `detail`.
  - **`detail` never holds a value or a secret:** names, ids, counts and what changed in words
    (`{"added": 2, "removed": 1}`), never a password, key, token, connection string or a
    secret's value. It's kept as `args.detail`, at most 4 KiB as JSON (larger, it's dropped
    whole and the row says `detail_dropped`), and a field named like a credential is replaced
    with `"[redacted]"` all the same, as arguments are below.
  - **Where it goes:** the same log, filters and sinks. `record` queues the row and returns; it
    never waits on the database. It's beside the gate's row for the request, not instead of
    it: the request's row says a route was called, the event says what that did.
  - **Wiring:** rolld hands the gate roll-access's writer (`Gate::set_audit`,
    `roll_access::audit::Products`), and the gate puts `roll_auth::AuditTo` in every request. A
    router without it (a product's own tests) records nothing; a test reads what a handler
    recorded by layering an `AuditTo` of its own. Work with no request (a background job) has
    no caller to attribute and doesn't use this.

- **Changes** (`source: "access"`, as GitHub's audit log has `personal_access_token.create` and
  Stripe a key's history): a token made (`create`), changed, rotated, revoked, approved, denied or
  tightened, a remembered approval forgotten, a request's approval decided, a client connected
  (`connect`, by the consent screen or a device's code) or a device refused, the policy, where
  approvals go, and audit sinks. One layer on `/v1/access` writes them (`api::audit_changes`), so a
  new route's changes are recorded without anyone remembering to. `args.by` is who (`operator` or
  the person's `usr_…`), `grant_id` the token it's about (so a token's own log tells who made,
  widened and revoked it), `resource` what else it names (an approval, a sink). Only what worked is
  recorded; a grant's own requests are already the gate's rows, so they aren't written twice. A
  device's code is never kept. A connection its own client revokes (`oauth/revoke` with its
  refresh token: `roll logout`, an MCP client signing out) has a `revoke` row by `its client`. A
  person reading their tokens' rows sees who else changed one (an admin), not from where. roll's own acts have rows too: a leaked token revoked (`leak`), a
  workload's token revoked (`workload`).
- **A person's sign-in to an upstream MCP server** (`source: "gateway"`, docs/mcp.md "A person's
  own sign-in"): `decision` is `connect`, `disconnect` (their own), `drop` (the operator's, or the
  upstream removed), `reconnect` (its tokens stopped working) or `step_up` (the upstream asked for
  more scope: `args.asked` and `args.scopes`, the scopes it wants now; docs/mcp.md "When an
  upstream needs more scope"), `route` `mcp.connection.<that>`, `resource` the upstream,
  `args.user` whose connection and `args.by` who did it. Never a token.
- The resource id is recorded (the user needs to know which database was dropped); paths, query
  strings and headers are not.
- Arguments are redacted before they're stored: any field named like a password, secret, token,
  key, credential or value has its value replaced with `"[redacted]"`, and strings are cut at 2 KiB.
  Names that only end in "key" are kept where they aren't secrets (a partition, sort, object or
  primary key, and roll queues' AMQP `routing_key`); a `routing_key` anywhere else is a credential
  (PagerDuty's integration key on an apps notification) and is redacted.
- A body field a route's catalogue row names as one that can hold a value (`redacts_body`: apps'
  saved `query` on `…/template/query` and `…/template/queries`, Postgres' `sql` on
  `/v1/endpoints/{id}/query` (`postgres_query`, `postgres_execute`), NoSQL's `query` on
  `/v1/nosql/databases/{id}/cql` (`nosql_cql`), Redis' `command` on
  `/v1/redis/databases/{id}/command` (`redis_command`: the command and its arguments, such as
  `SET`'s value, `AUTH` or `CONFIG SET requirepass`), a sandbox's `command` on roll apps'
  `…/sandboxes/{sbx}/exec` (`apps_exec_sandbox`), an agent sandbox's `command` and `env` on
  `…/sandboxes/{id}/runs` (`agents_run_sandbox_command`), and a shell's typed keystrokes, `data`, on roll
  apps' and roll previews' `…/shell/sessions/{sh}/keys`) is kept only as its length (an array's as
  the length of its JSON),
  `"[redacted, N bytes]"`, in the log, the operator's inspector and an approval's chat card. The
  approval itself keeps it whole, so the person deciding in the dashboard reads what would run,
  and its request hash binds the exact text. An upstream MCP server's tool call
  (`/v1/mcp/upstreams/{id}/tools/{tool}/call`) names its `arguments` the same way: its approval
  keeps them beside the tool, redacted and cut as above, and its chat card keeps only their keys
  and each one's length.
- The log is kept for 90 days (`ROLL_ACCESS_AUDIT_DAYS`; older rows are deleted 5,000 at a time,
  so a large prune never holds the database's write lock; a chained log is cut only at a signed
  digest, "Tamper evidence" below) and read through `/v1/access/audit`,
  filtered by grant, person, connection, product, decision, source and time. A person reading it sees their
  own tokens' rows and what they did themselves.
- An OAuth connection (each `roll login`, each MCP client's) that ended as long ago as the log
  keeps is forgotten with its secrets, networks and approvals, and so is a kept client no grant
  names any more: neither piles up. Scoped tokens stay listed.

Each node writes its audit rows through one writer, which takes what's queued (up to 512 rows)
and writes it in one statement (`Store::queue_audit`): a write per request, serialized, held a
token's requests to ~9k a second on one node; batched, ~110k (`gate_latency`, release, 32
callers), every row kept.

- A batch the database refuses (an outage, a failover longer than code-sql's own retries of about
  10 seconds) is kept and tried again, from 100 ms between tries doubling to 5 seconds, for as
  long as it takes: no row is dropped. When the batch fails but its first row alone goes in, the
  database is answering, so the rest are tried one at a time and only a row it refuses waits. A
  NUL (a path's `%00`) is dropped from text, since Postgres refuses it.
- What a node holds is bounded: the writer's batch (512 rows) and its queue (4,096). A full queue
  has the request write its own row; if the database refuses that too, the request waits for
  room in the queue. At the bound, requests wait; rows are never dropped. Decided 2026-12-05
  (gap review 6: a 60-second failover lost every row written meanwhile).
- With the chain on, a row written late keeps its time but takes its `seq` when it's committed,
  so a sink still gets it ("Audit sinks").
- At shutdown, rolld waits (up to 5 seconds) for the queue to be written. As before, these writes
  aren't synced: a crash, or a shutdown while the database is refusing rows, can lose the last
  moment's rows.

### Tamper evidence

The audit log sits in the same database as the grants it records, so someone who can write that
database could edit or delete its rows. As CloudTrail's log file validation does, and as roll
secrets' audit log does (docs/secrets.md, "Tamper evidence"), the log is a hash chain with signed
digests, so such a change shows. It reuses `crates/roll-secrets-chain` (the hash construction, the
digests, the keys and the walk that checks them); roll-access's rows have a canonical form of
their own there (`access.rs`). It's on with the deployment key (`ROLL_SECRET_KEY`, or the same key wrapped or sealed; a
rotation's previous and next keys check heads and open the digest key too: docs/secrets.md, "Key
rotation"); without the key nothing is chained
(a chain without a key proves nothing to a database writer) and rows go by age as before.

- **The chain.** Every row gets a `seq` (1, 2, 3… for the whole deployment) and `hash =
  sha256(previous hash, row)`, written in the row's own transaction. The row's bytes are every field
  above, length-prefixed, under the label `roll-access:audit:v1` (so a row of roll secrets' chain
  never passes as one of these, or the other way round); `args` and `rule` are hashed as JSON with
  their keys sorted, so they hash the same from the writer, the database and an export. A NUL is
  dropped before hashing, as before storing.
- **One chain, many nodes**, ordered as roll secrets orders a project's chain: a sequence taken in
  the transaction. The writer's batch (up to 512 rows) first claims the chain (`Conn::claim`, an
  advisory lock on Postgres), then takes the head (`audit_head`: `UPDATE … SET seq = seq + n
  RETURNING`) and numbers and hashes its rows in order from it, reading committed, so batches from
  several nodes queue on the claim instead of forking the chain or re-running; SQLite has one
  writer. The chain is computed inside the write from the head as the database has it then, so a
  write that re-runs computes it again. A unique index on `seq` refuses a second row at one place
  anyway. The cost: the writer's batches go one at a time across the fleet.
- **The head's MAC.** The head carries an HMAC-SHA256 of `{seq, hash, start}` under a key derived
  from `ROLL_SECRET_KEY` (its own label), checked before it moves and remade after. A database
  writer can recompute every hash but can't move the head to match: not back over rows they cut
  from the end, not forward over rows they rewrote, not where the log starts. A head that fails is
  never MACed or signed again: it stays broken (`head`) until someone looks.
- **Digests.** Every hour (every node looks every five minutes; the digest's write is the claim, so
  one signs) a digest row joins the chain: `source: "audit"`, `decision: "digest"`, `args:
  {through}`, and `digest`, a JWS (EdDSA, `typ` `roll-audit-digest`) of `{project: "access", seq,
  hash, last_at, at, start}`: the row before it and where the log starts. Gaps are recorded as roll
  secrets records them (a digest after more than two hours unsigned carries `gap`). Sinks get
  digests like any other row, with every row's `seq` and `hash`, so a SIEM holds roll's signatures
  outside the database.
- **The digest key** is roll-access's own Ed25519 key, never roll secrets' (docs/secrets.md says
  each signer has a key of its own: a leak of one forges nothing the other signs). Its private half
  is sealed (AES-256-GCM) under a key derived from `ROLL_SECRET_KEY`, bound to its kid and public
  half; a key row is roll's only when that opens and matches, so a key a database writer adds
  neither signs nor checks. It rotates on roll secrets' schedule, every 90 days
  (`ROLL_SECRETS_AUDIT_KEY_ROTATE_DAYS`): the new key signs at once and the old one retires but
  stays published, since its digests stay in the log.
- **`GET /v1/access/audit/digests`** (access read; a signed-in person who isn't an admin gets a 404)
  answers `{chain, chained, head: {seq, hash, at, start, signed_at, intact}, jwks: {keys, pulled},
  digests: [{seq, at, hash, digest}]}`: the head, the digest keys, the newest digests. Save it
  (`roll --json access audit digests > keys.json`) somewhere roll can't write, and again after a key
  rotates.
- **Retention** cuts the chain only at a digest older than the log's days, which is then where the
  log starts: the digest written in the cut's transaction signs the new start, and the rows before
  it go afterwards, 5,000 at a time (an export never includes them). Rows removed from the start
  any other way are a `cut`. Rows from before the chain began have no `seq` and go by age.
- **Verifying.** `roll access audit verify` reads the head and keys, then the chain from where the log
  starts (`GET /v1/access/audit?format=jsonl&after=<seq>&limit=10000`, page after page: `after`
  answers the chain in its order, with `seq`, `hash` and `digest` on each row), and walks it on the
  machine it runs on with roll secrets' walk: every row's hash, every digest's signature and what
  it signed, gaps, and the head (`truncated`, `rewritten`, `head` when the server says its MAC
  fails). `--since TIME` walks from the digest before then; `--save FILE` keeps what it read;
  `--file FILE --jwks keys.json` checks a saved export offline against keys saved earlier, with no
  server. An export's rows after its last signed digest are chained but unsigned (whoever holds the
  file could rewrite them and their hashes, or add some), so `--file` names them (`unsigned:
  {from, to}`) and exits non-zero unless `--allow-unsigned-tail`, as `roll secrets audit verify
  --file` does (compare them with a sink's copy). Decided 2026-12-04. Without `--jwks` the server's own keys are used and the answer says so: keys fetched
  from the server being checked vouch for themselves. A break is `{seq, reason, detail}` with
  roll secrets' reasons (`edited`, `missing`, `rewritten`, `signature`, `truncated`, `cut`, `gap`,
  `head`, `stale`) and the command exits non-zero. An admin's export is the one that verifies: a
  person's own rows have gaps, and the address on another person's change is left out.
- **What it proves:** a row edited, deleted, added or reordered after it was written, from either
  end or the middle, shows, because the chain no longer matches the head's MAC or a digest roll
  signed. A database admin who rewrites every row and recomputes every hash still needs the head's
  MAC key and the digest key to sign again, and both are sealed under `ROLL_SECRET_KEY`, which the
  database doesn't hold.
- **What it doesn't prove:** someone holding both the database and `ROLL_SECRET_KEY` can rewrite
  anything and sign it again. Someone who can write only the database can put back a copy of the
  rows and head from earlier: once that copy's newest digest is over two hours old, the next digest
  records the gap, but rows from the last two hours can go unseen; only a copy outside the
  database catches that (a sink that already received the digests the copy lacks, or a saved
  `keys.json`). The log never held what was never written: a crash can still lose the last
  moment's unsynced rows. It says the log is the one roll wrote, not that every request was logged.
- **Its cost** is on the writer's one thread: each row's canonical bytes and SHA-256, and one head
  update a batch. Measured 2026-12-02 on a shared 36-core host at load 45-70 (noisy): a loop of
  50,000 rows through `queue_audit` on SQLite, debug build, three alternating rounds, wrote 29-35k
  rows a second unchained and 13-15k chained (debug leaves `sha2` unoptimised, which overstates
  it); in release, chaining alone costs 4.8-7.8 µs a row on one core (130-200k rows a second).
  Release end to end and Postgres weren't measured. A request doesn't wait for its row while the
  queue has room, so the cost shows as a longer queue, and past 4,096 queued rows as requests
  writing their own.

### Audit sinks

The operator can stream the log to a SIEM (Datadog, Splunk, a Lambda) or an OpenTelemetry
collector: "Send the log to your own tool" under "Everything they did", `roll access sinks add https://…` (or
`--otlp https://…/v1/logs --header NAME`), or
`POST /v1/access/audit/sinks {url, from_start?, kind?, headers?}` (`roll-access/src/sinks.rs`).
A sink's `kind` is `webhook` (the default) or `otlp`.

- A sink is a public HTTPS URL (roll-net's guard, no redirects, 10 s, the answer read to 64 KiB).
  It gets new rows in order, in batches of up to 200: `{sink, source: "access", events:
  AuditEvent[]}`, signed as every roll webhook is (roll code's), so one receiver takes all of
  them: `X-Roll-Signature-256: sha256=<hex HMAC-SHA256 of "{timestamp}.{body}">`,
  `X-Roll-Timestamp: <unix seconds>`, `X-Roll-Delivery` (the same when a batch is sent again, so a
  receiver drops what it has) and `X-Roll-Sink: <id>`.
- The signing secret (`whsec_…`) is shown once and kept sealed with `ROLL_SECRET_KEY`, bound to
  its sink; without the key, streaming is off. `ROLL_ACCESS_SINK_ALLOW_PRIVATE` allows plain http
  on a private address (local development only).
- Rows carry their place in the audit chain (`seq`, `hash`), and the hourly digests arrive as rows
  too (`source: "audit"`, `digest`): a receiver keeps roll's signatures outside its database
  ("Tamper evidence").
- **Over OTLP** (`kind: "otlp"`; AgentCore's observability, Teleport's and Datadog's audit
  forwarding): the URL is a collector's OTLP/HTTP logs endpoint (`https://collector.example/v1/logs`,
  under the same guard), and each batch is one `ExportLogsServiceRequest` in OTLP's JSON encoding
  (`Content-Type: application/json`): resource `service.name=roll`, scope `roll.access`, a log
  record a row. A record's `timeUnixNano` is the row's time, its `body` a short summary
  (`allow tool postgres_query (200)`, `audit digest through seq N`), its severity `WARN` for a
  denial or a 5xx and `INFO` otherwise, and its attributes the row's fields as the webhook sends
  them (`seq` and `hash` among them, a digest's `digest`), less `args`: never arguments or answers.
  Objects (`rule`) go as their JSON text. The digests are records too.
- An `otlp` sink has no signing secret and its batches no `X-Roll-*` headers (collectors don't
  read them): the collector's own `headers` (`{"Authorization": "Bearer …"}`, `DD-API-KEY`,
  `x-honeycomb-team`) authenticate it. They're sealed with `ROLL_SECRET_KEY`, bound to the sink
  (apart from any secret), sent on every batch, and never returned or logged: the sink's `headers`
  lists their names only. At most 8, 8 KiB all told, plain-text values, none roll sets itself
  (`Content-Type`, `Host`…); a webhook takes none. `roll access sinks add --otlp URL --header NAME`
  reads the value from stdin (`NAME=VALUE` takes it from the argument).
- A collector that answers 2xx with `partialSuccess.rejectedLogRecords` above 0 took the batch only
  in part. OTLP says a client must never send such a batch again (it would duplicate what was taken
  and still not take the rest), so the cursor moves past it: the sink's status is `partial` and its
  `error` says `<host> rejected N of M log records: <the collector's errorMessage>`, and the
  operator's feed gets `sink_partial` (at most once an hour a sink). The sink keeps its last
  partial (`last_partial_at`, `last_partial_rejected`) through later failures, until a later batch
  is taken whole. The rejected rows stay in roll's own audit log and its chain. Decided 2026-12-04
  (OTLP's rule; the 2026-12-04 review found the first version re-sending such a batch forever,
  holding every later row back).
- Any other failure, a 4xx or a 5xx, holds the batch and tries again below: for an audit log,
  holding beats skipping, and fixing the collector resumes it. A collector's own message (OTLP's
  `google.rpc.Status` `message`, or a short plain-text body; never markup) follows the status in
  `error`, at most 200 characters. A 429 or 503 with `Retry-After` (seconds or a date) waits that
  long, at most 6 hours, instead of 5 minutes.
- A receiver that refuses a batch for good: an admin skips it with "Skip this batch"
  (`roll access sinks skip <id>`, `POST …/sinks/{id}/skip` → `{skipped: N}`, the rows it never gets),
  the operator's only and in
  the audit log as `skip_sink_batch`. roll never skips one on its own. Decided 2026-12-05 (gap
  review 5: a collector refusing one batch held every later row back with no way past it).
- Each sink keeps a cursor. With the chain on (`ROLL_SECRET_KEY`), it's the last row's `seq`:
  `seq` is taken under the chain's claim in the row's own transaction, so it follows commit order
  with no gaps, and a row written late (held through a database failover, or from a node whose
  clock lags) still comes after the cursor and is sent. Without the chain it's the last row's time
  and id, and only rows 30 seconds old go (a row is written just after its request, so a cursor
  never passes one still being written); a row written later than that, or by a node whose clock
  is more than 30 seconds behind, is never sent. A sink made before the chain was on sends the
  unchained rows it hasn't yet, then moves onto the chain just before the first chained row past
  its old cursor (a row it already had may come again; none is lost). Decided 2026-12-05 (gap
  review 6).
- The lease holder wakes on committed audit rows, retries and the end of settlement waits. It
  sends batches until a sink has no full one waiting (up to
  5,000 rows a sink a sweep). A node claims a sink's batch in the store before sending it (a
  compare-and-swap on its cursor), and claims and waits are on the database's clock, so one batch
  goes from one node whatever the nodes' clocks say (a claim lasts 2 minutes). A failed batch is
  sent again 5 minutes later, or at once with "Retry now" (`POST …/sinks/{id}/retry`). Rows the
  log prunes before a sink catches up are gone. At most 10 sinks.

## Users' own tokens

A person's session is a grant built from their project roles ([members.md](members.md),
[People's sessions](#peoples-sessions)), and a person's own token reaches only what both its rules
and that session grant allow, as it is on each request (`roll_auth::SessionGrant` beside the
token's grant): removing someone from a project stops every token of theirs there at once, and
their tokens confined to the project are revoked (D7).

With accounts (docs/accounts.md), a signed-in person who isn't an admin makes tokens and connects
MCP clients for themselves, as GitHub's fine-grained tokens act for the person who made them:

- Sudo mode (docs/accounts.md): a token made from a session (a person's, or an admin's) needs a
  sign-in or a confirmation in the last two hours, else 403 `{code: "reauth_required"}`; the
  dashboard asks "Confirm it's you" and makes it then. The operator's token and a token's own
  tokens have no session to prove.
- **Step-up** (`Access::needs_step_up`, one condition for every product): a session gives rules
  that could `reveal` or `admin` on any product (an `ask` as much as an `allow`: one approval and
  the token reads, and whoever approves may not be who connects it), or that reach where a product
  asks for a recent sign-in (roll secrets' step-up environments, docs/secrets.md "Step-up"), only
  within two hours of a sign-in or a confirmation, else 403 `{code: "reauth_required"}`. It's asked
  wherever rules reach a token: a consent (an OAuth client's, an MCP client's connect at
  `/v1/mcp`, a device's), an OAuth step-up widening a connection, a token's change of its rules,
  lifetime or `ask_otherwise`, an admin's approval of a waiting token, an approval that's
  remembered (it widens the grant for a while), the approval of an access request (`GRANT`) or of
  an elevation (`ELEVATE`): each widens the grant for a while, by the rule asked for or the role's
  rules (denying never asks; a chat button has no session to confirm, so such an access request or
  elevation is approved on the dashboard, and the button answers with its link), and a new secret
  for rules already given (a token's rotation; a machine client's making and rotation: its secret
  is a token). An enterprise app's new secret isn't: it gets a token only with a person's assertion
  from the identity provider. `deploy` isn't one: it
  acts, it doesn't read values. Products that take a token without asking it for a recent sign-in
  (roll apps' production values, review 28) rely on this.
- `POST /v1/access/tokens` with their session makes a grant with `user: "usr_…"`, and so does the
  consent screen. A token theirs makes is theirs too.
- **An admin approves what reaches far** (GitHub's organization approval of fine-grained tokens).
  The policy's `approve_people` (`["admin", "reveal"]`, set under Connections, "Rules for your team") names
  actions. A person's own token whose rules reach one of them, or that asks for anything else, is made
  `pending`: it answers 403 `pending_approval` until an admin approves it (403, not 401: an MCP
  client given a 401 signs in again, for a connection that's only waiting)
  (`POST /v1/access/tokens/{id}/approve`) or denies it (`…/deny`: revoked, "an admin denied it").
  Admins are mailed when one waits (who asked, what it may do, where to decide; never a secret).
  A person is told first: `GET /v1/access` lists `approve_people`, and the new-token page and the
  consent screen say "an admin approves this first" as soon as the rules reach one of them.
  Each decision is kept (`approved_at`, `decided_by`) and audited (source `access`, decision
  `approve` or `deny`, as GitHub's organizations log a token request approved or denied).
  Only an admin decides, never the person or a token, and the person is mailed either way
  (`roll token list --pending`, `roll token approve|deny <id>` from the CLI).
  Widening an approved token's rules past the policy makes it wait again, in the same
  transaction. A waiting token's rules can't change until an admin decides (409), so an approval
  never takes rules the admin didn't see. A person's OAuth connection waits the same way. One
  their token makes stays within that token, so it doesn't wait. A person's token made before the
  policy asked keeps working, and an admin's checkup lists it as `unapproved` to approve or deny.
  Admins are mailed at most once an hour per waiting token, across nodes (each mail is claimed
  through the store before it's sent).
- **It acts as them, never as more.** On every request the evaluator looks the person up as they
  are now (`roll_auth::Sessions::person`, never cached): disabled or gone, the token answers 401.
  A product's own background work that looks a stored grant up (`roll_auth::Grants::grant`: a
  sync a token made) gets `None` for it then too (`Sessions::person_now`), as it does for an OAuth
  connection the policy's `oauth_clients` no longer lists. roll's own work for a grant that must be
  decided as the grant's request (MCP Events' webhook deliveries reading their feed) goes through
  the gate in process with `roll_auth::ActAs(<grant id>)`: never on a request off the network, never
  with an `Authorization` header; the evaluator looks the grant up by id, as usable as its token is
  now, narrows it to reading, and decides and audits as for that token (not counted as its use).
  An admin's token runs as the operator's, narrowed. Anyone else's token runs as their session
  would: only routes their session may call (the gate's `User`, `UserOrCredential`, `Product` and
  `Public` rules, which it hands the evaluator as `roll_auth::RouteAccess`), as them
  (`roll_auth::SignedIn`, no `Operator`), then narrowed again by its rules and, on a member
  product, by their session's grant. So roll code sees their own owner (git checks the repo as them
  before it takes the gate's word), projects are the ones they're a member of, secrets are those
  projects' as their roles allow, search clusters are their own, and every other product answers
  `403 operator_only`, whatever the rules say.
- roll code isn't a member product, so a person's token reaches it by its own rules alone, and
  roll code asks the person (their own owner, their repos). Their session's grant holds no rule
  for roll code and never narrows a token there. Where roll code narrows a list itself before it
  cuts a page (its search across repos, `GET /v1/code/search`: rolld's `CodeReach`), it keeps
  each repo as the gate's filter of the answer would: the token's rules and the policy's
  guardrails. A product that checks another product's resource for a token asks the gate
  (`Access::acting_may`), never the session's grant.
- A request that hands a member product another product's resource (the roll code repo a roll
  apps service builds from) is decided for a person by what they may do with it themselves:
  `Access::acting_may` as them on that product's read route, which for a person's session is the
  product's own answer about them (roll code's read check, registered with
  `Resolvers::person_reach`). Their session's rules never decide it (they hold none for roll code).
  A person's token needs both its own rules and that answer, so a token reading roll code on `*`
  still lends only the repos its person reads. A repo they can't read is a 404, as roll code
  answers it.
- They see and manage only their own tokens, connections, approvals and audit rows, and **they
  decide their own token's approvals** (a token never decides one). The operator sees everyone's.
- A token or connection made from an admin's session is that admin's too: it acts as the operator
  while they're an admin, as their own session would once they aren't, and stops when their
  account does. Tokens made with the operator's token belong to nobody.
- A person holds at most 100 live tokens and connections (`USER_MAX_GRANTS`), so nobody signed in
  can fill everyone's room (10,000 live grants in all).
- The builder and the consent screen offer only what they reach (`GET /v1/access` answers
  `{kind: "user", reach: ["code", "agents", "workspace", "search"]}`).
- **Their tokens' news is mailed to them** (GitHub mails a token's owner), as well as posted
  where approvals go: a token, MCP client or device added to their account (at once, as GitHub
  mails "a new personal access token was added": what it may do, the network it came from and
  where to revoke it, so a phished device code or a stolen session reaches its victim), an
  approval one of their tokens waits on (when they decide it: not when the policy hands it to
  named approvers), a token of theirs used from a new network, one roll revoked as leaked, and, once a day, the ones that expire
  within a week (made for more than a day). Each person hears of their own tokens only, a
  disabled person hears nothing (`roll_auth::Sessions::tell`, accounts' mailer).
  - **A mail holds roll's words, not anyone else's.** Names are shown as words only (`mail_name`:
    letters, digits, spaces, `-` and `_`, 40 characters), since a token's or client's name is
    anyone's text; an approval's mail names the token, the product and the action, never the
    resource or the request's arguments (a request can name anything), and why it asked only in
    roll's fixed words ("Who is told, and why it asked"); a leak's mail doesn't say
    where it was found (the token's page does). No secret, and every link is to roll's own pages.
  - **No floods:** one approval mail per token per person every ten minutes, across every node
    (each is claimed through the store before it's sent; more show on the approvals page), and at
    most 20 mails a person an hour on a node besides.

## Managing grants

- The operator manages grants. A grant may too when it has `admin` on product `access`, and then
  only grants it covers entirely, before and after a change: rules within its own, an expiry no
  later than its own, (when it has an IP allowlist) addresses within its own, and (when it has a
  rate limit) a limit no higher than its own. It can never make a token more powerful than it is,
  one that outlives it, one usable from elsewhere or one that may make more requests, and never
  changes its own addresses.
- A grant reviews and comments in roll code only as itself (`token:<name>`): the gate drops
  `X-Roll-User` and sets `X-Roll-Agent`.
- The operator's policy (`/v1/access/policy`, `roll access policy`) caps every grant's lifetime
  (`max_days`) and can require that every grant expires; a grant made or changed after must fit,
  OAuth connections included (GitHub's organisation token policies, Cloudflare's TTLs). A
  product may cap tokens that reach it more tightly (`Access::lifetime_cap`): roll secrets'
  policy's `max_token_days` caps every grant with a `secrets` or `*` rule (docs/secrets.md,
  "Guardrails"), refused as a 403 naming that policy. Both are one check,
  `Access::meets_policy`, on every path that writes a grant's rules or lifetime or issues it a
  secret: tokens and machine clients (refused past it), consents, devices and step-ups (the
  connection ends within a product's cap instead, `Access::within_cap`, and the consent screen
  says so from the catalogue's `lifetime_caps`), remembered approvals (a capped rule is remembered
  until the cap at most) and enterprise apps' connections, which live as long as the policy
  allows; `tests/policy_callers.rs` fails on a writer that doesn't ask.
  `max_idle_days` stops a grant nobody has used for that long (since its last use, or since it was
  made): an unused credential is risk with nothing to show for it. `max_rate_per_minute` and
  `max_tokens_per_person` cap what one person's grants add up to ("Caps per person"). The evaluator reads the policy at
  most every 10 seconds, so a change reaches every node within that.
- For agents, the policy also holds (Stripe asks a person before refunds whatever a key allows;
  PlanetScale sets MCP access org-wide): `agents_ask` lists requests an agent asks a person for
  first, whatever its token allows (`[{product, actions?, environments?, hours?}]`, e.g. apps
  `deploy` in `production`, or only at night: "Time windows"): only requests made through roll's MCP server, so CI and scripts calling the API
  aren't held; an approval already given still lets the call through. `mcp_lockdown` and
  `mcp_read_only` hold every token's and OAuth connection's MCP to lockdown or to reading,
  whatever its URL asks (the operator's own connection isn't held). `mcp_require_grant` takes agents only as
  grants: the admin token, an admin's session and an open daemon get a 401 with OAuth's challenge at
  `/v1/mcp` (as Stripe's MCP server refuses full-access keys from 2027-01-11), so no agent connects
  past these controls. The four hold roll code's own `/v1/code/mcp` too (docs/code/mcp.md, "The
  deployment's policy"), read as `/v1/mcp` reads them: its owner tokens, bots' tokens and review
  apps are held to lockdown and to reading as tokens are, what `agents_ask` covers is refused
  (`403 agents_ask`, since that server has no approvals to wait on), and under `mcp_require_grant`
  every caller there gets a 401 saying to connect to `/v1/mcp`, bots' turns included. The
  operator's own token is held there only by `mcp_require_grant`, as at `/v1/mcp`. A quiet call (a completion, `roll_find`'s lookups, an MCP Events
  webhook delivery reading for its grant) that `agents_ask` covers is refused, nobody asked; only
  the credential guard's scan, whose answer reaches nobody, isn't held. `oauth_clients` lists the
  OAuth clients that may connect (empty: any): a host (`claude.ai`, `*.example.com`), an exact
  `https://` URL, `localhost`, an app scheme (`cursor:`) or `device`; a registered client matches
  only when every redirect it registered does (docs/mcp.md, "Authorization"). One left out gets
  no consent, no token and no use of a connection it has, which isn't revoked: allowing it again
  brings it back. `flow_guard` (`ask`, the default; `refuse`; `off`) is what an agent's call that
  sends data out does once its token read outside text and private data in the last hour
  (docs/mcp.md, "Flow guard"); the API's own calls are never guarded. `flow_guard_acts` (a list
  of actions, `["delete"]` when left out; `[]` for none; `read` and `scan` refused, `400`) holds
  more: an agent's call needing one of them asks (or is refused, by `flow_guard`) once its token
  read outside text in the last hour, private data or not, so an issue saying "delete project
  prj_x" can't drive the delete on the token's rules alone. `delete` alone by default (rare for an
  agent, hard to undo); `deploy` and `admin` opt in (docs/mcp.md, "Flow guard", "Acting on outside
  text"). `unusual` (`alert`, the
  default; `ask`) is what a token's unusual request does besides its alert ("Unusual behaviour").
- The secret is shown once, at creation. The store keeps its SHA-256, and a scoped token's `hint`
  (`rlt_…a1b2`: its prefix and last four characters, as Stripe lists keys) so a token found in a
  config or a leak report can be matched to its row; rotating changes it. The last six characters
  are a checksum of the rest, so the hint tells nothing about the secret. An OAuth connection has
  none (its tokens change every hour). The search on Connections takes a whole token pasted in,
  turns it into its hint in the browser, and sends only the hint: the secret is never sent (the
  list refuses a `hint` or `q` that holds one, `400`).
- A product that makes tokens of its own for its caller (roll secrets' project tokens) makes them
  with `Access::create_grant` and the caller's request: the function `POST /v1/access/tokens` is,
  with the same owner, coverage, policy and caps, never a second way in. Its page lists them with
  `GET /v1/access/tokens?product=&resource=`.
- A workload that proved who it is (roll secrets' identity logins: a CI job's OIDC token) gets a
  token for 5 to 60 minutes from `Access::mint_workload`: rules within the identity's scope, owned
  by whoever set the identity up (none while they can't sign in), its `ip_allow` the identity's.
  The login is the authentication, so no caller is gated. Workload tokens (`kind: "workload"`)
  stay out of the token list (`?kind=workload` lists them instead, a page at a time), the checkup, the expiry
  digest, new-network notices and the tokens' caps (10,000 live of their own, 1,000 per owner; bootstrap
  tokens, machine credentials and their machines' logins, below, aren't counted), and go a day after
  they end. One is fixed: never edited, rotated or grown by a remembered approval (`409`), only
  revoked or left to end. It makes and changes no tokens (`403`): what it made would be a
  credential nobody set up. The product that minted it stops it with `Access::revoke_workload(id,
  why)` (its identity deleted): only a workload grant, with why and an audit row. Their requests are audited as any token's, and each mint is a row.
- **Bootstrap tokens and machine credentials** (`crates/roll-access/src/store/bootstrap.rs`) are
  secret zero for a machine with no platform identity (bare metal, on premises), as Akeyless'
  Universal Identity and Vault's AppRole `secret_id` are. roll secrets' machine identities use them
  (docs/secrets.md, "On a VM"); nothing else does.
  - **A bootstrap token** (`rlbt_…`, `Access::mint_bootstrap`) is a workload grant with no rules:
    single-use, 1 to 60 minutes, optionally bound to addresses (`ip_allow`), owned as a workload
    token is (refused while its owner can't sign in). Its id names its **chain**.
  - **Exchanging it** (`Access::redeem`) spends it and makes a **machine credential** (`rlmc_…`): a
    workload grant with no rules either, of the chain, for 1 to 720 hours, bound to the bootstrap
    token's addresses. The machine exchanges that credential the same way at half its life: the new
    one is made and the old one spent in one write. A credential only logs its machine in
    (`Access::present_machine`), and the token its login gets (`Access::mint_workload_via`) joins the
    chain; that mint is refused once the credential isn't live, in the same write.
  - **Neither opens anything at the gate**: their secrets are of their own kinds (`bootstrap`,
    `machine`), which `Store::by_secret` never answers, so a request bearing one is a 401. Both carry
    a checksum, are in `SECRET_PREFIXES` and are kept as their SHA-256 only, and every use is looked
    up in the store: nothing is cached.
  - **A spent one presented again ends the chain.** A spent secret is kept (`revoked_why = 'spent'`)
    until it would have ended. Presenting it (a second exchange of a bootstrap token, a replaced
    credential used to log in or to exchange) means a copy exists somewhere: every live grant of the
    chain is revoked in the same write (the current credential and every login's token), whichever
    side used the copy first. The audit log has a `reused` row (`decision: "revoke"`) and the
    operator's feed a `secret_revoked` alert. A presentation from an address the grant isn't bound to,
    of the wrong kind, or after it ended is refused and changes nothing.
  - **A lost answer is retried once.** An exchange presented again within `RETRY_GRACE_MS` (two
    minutes) of its spending, while the credential it made has never logged in or been exchanged,
    is the machine retrying after a lost answer (a timeout after the commit, a proxy's 502): a new
    credential is made, and the unanswered one and the spent secret are both kept as
    `spent, retried` in the same write, so a third presentation of either ends the chain. A thief
    racing the machine inside the grace leaves the other side holding a spent secret, which ends
    the chain at its next use. A login (`present_machine`) with a spent credential always ends it.
  - **Not in the workload caps.** They open nothing and live as long as their machine, so they'd
    fill the room every CI login shares: `MAX_WORKLOADS` and `OWNER_MAX_WORKLOADS` count only
    workload grants outside a chain. Their caller caps them (roll secrets: 1,000 chains per identity
    whose newest secret hasn't ended, revoked or not, counted in the write that records the chain,
    and 60 bootstrap tokens a minute per project). A machine's logins (`mint_workload_via`) count
    toward its own chain instead, at most `CHAIN_MAX_LOGINS` (5) live, in the write that mints
    one (`409` past it), so a maker's fleet never refuses their own CI's logins.
  - **Leaked**, either is revoked with its whole chain, as a token is (below).
  - `Access::revoke_chain(chain, why)` ends a chain (roll secrets: the identity deleted, disabled or
    cut off). Chains are listed with `?kind=workload`, and go a day after their last secret would
    have ended.
- `last_used_at` and `last_used_ip` are written at most once a minute per grant.

### Tighten to what it used

A token's page (or `roll token tighten <id> [--apply]`) proposes its rules narrowed to what its
requests used in the last 30 days, allowed ones and ones that ran on an approval
(`GET /v1/access/tokens/{id}/tighten?days=`, `roll_access::tighten`), as AWS's access analyzer
writes a policy from activity:

- Each proposed rule is within the rule it came from: the same product (one rule per product a `*`
  rule was used for), environments, paths and effects (`ask` stays `ask`), only the actions used,
  and the resources used, by id, when the rule named every resource or ids (at most 20).
- A rule placed by project keeps its project: a resource can leave the project, and its id would
  still match. An action used without a resource (a list, the product as a whole) keeps the rule's
  resources. What a person allowed for a while is never made permanent.
- The server checks the proposal is covered by the token's rules and passes the rules' own checks,
  else proposes them unchanged; a token that made no allowed requests is proposed unchanged (revoke
  it instead).
- Applying it (`POST …/tighten {from, days?}`, the operator's) makes the proposal again and swaps
  the rules only if they're still `from`, the rules it was shown from: a change in between is 409.
- What it went by: one audit row per request, plus one per second check (a copy's or a link's
  reveal), so an action a request needed twice isn't dropped. A request that ran on a rule for a
  while counts for a rule with the same product and action, which can keep an action that rule
  didn't need; it never widens one.

### Rules that match nothing

A rule can be well formed and still never match a request. In a token that gives nothing. In a
guardrail it says something other than it does: one limited to an environment, a folder or a
preview roll can't tell holds everything it might be about ("Guardrails"), and one for an action
nobody can take holds nothing. So roll refuses one where it's written (400, with the entry and
why), and names the ones saved before:

- **A preview by its own name** (`pv-12`, `pv-*`) in `environments`: rules know every preview's
  environment as `preview`, which stands for all of them. On product `previews`, a list that
  doesn't cover `preview`. An environment a person made and named `pv-…` themselves does go by that
  name: a rule saved for one goes on holding, and the refusal and the checkup say so, but no new one
  can be written. Give it another name, or name its project or service instead.
- **`environments` on a product without any.** Requests about secrets, apps and previews carry an
  environment; one about a Postgres database, a stream or a bucket carries none, whatever project
  it's in. Name the project or the resources instead. This is about rules and `never`: an
  `agents_ask` or `approval_rules` entry also covers a request about no environment, so there it
  holds all of the product.
- **`paths` on a product without folders** (only secrets has them).
- **Actions the product has none of** (`deploy` on Redis). A token's rule is refused when it has
  none of its actions; a policy's entry when it lacks one it names.
- **A product no route is about yet.**

What a product has is read from the catalogue (`roll_access::never_match`), so a new route changes
the answer by itself. `*` stands for every product, so in a token only a preview's own name is
refused there.
It's checked wherever rules come from outside: making and editing tokens, machine clients, OAuth
consent and device sign-in, a company's apps, a token exchange that names rules, an agent's request
for access, a person's for an elevated role (its environment), the simulator and the policy, over
MCP and Terraform too. What was already in the token or the policy stays as it is: an edit isn't
held up by it, and nothing that worked stops working. The checkup names it: `matches_nothing` on a
token, and `policy` for the policy's entries.

### Checkup

"Everything they did" (`/dashboard/access/audit`) opens with what needs attention (`GET /v1/access/checkup`, `roll_access::checkup`,
`roll token checkup`, which prints each fix's command),
as Google's security checkup and GitHub's security overview do: each live token with a finding,
most serious first, and its fix.

| finding | when | fix |
| --- | --- | --- |
| `everything` | a rule allows delete, reveal or admin on every product's resources, without asking | tighten |
| `refused_identity` | a machine client trusts a CI identity that roll's shared-issuer rule refuses at sign-in now (roll-oidc's, as sign-in checks it): its next sign-in fails | rotate it to an identity that names one project or repository (`rotate_identity`; `roll token client rotate <mcl_…> --issuer … --subject …`) |
| `matches_nothing` | one of its rules can never match a request ("Rules that match nothing"): it gives less than it says | change its rules (`edit`) |
| `never_expires` | no expiry | give it one |
| `secret_client` | a machine client that signs in with a secret | rotate it to a key or CI's own identity (`rotate_client`) |
| `unused` | no request in 30 days (or never, 30 days after it was made) | revoke |
| `narrower` | its requests in the last 30 days needed less than its rules allow (its tighten proposal is narrower; the hourly scans', 200 recently used tokens a scan, taking turns: "Stored findings") | tighten |
| `roams` | used from five or more networks, with no address limit | limit its addresses |
| `over_cap` | past a cap per person the policy set after it was made ("Caps per person"): no rate limit or a higher one than `max_rate_per_minute`, or one of the least recently used tokens of a person holding more than `max_tokens_per_person` (as many as they're over by; never a decoy) | lower its rate (`limit_rate`; `roll token edit <id> --rate <n>`), or revoke it |
| `suspended` | suspended (first: it doesn't work) | resume it, or (its sponsor offboarded) name a sponsor |
| `pending` | a person's token waits for an admin's approval: it doesn't work until one decides (left out of the person's own checkup) | approve or deny it |
| `unapproved` | a person's token that reaches what the policy has an admin approve, made before the policy asked | approve or deny it |
| `review_due` | its sponsor's access review is due ("Access reviews") | its sponsor confirms it |
| `no_sponsor` | no person owns it and nobody sponsors it | an admin names a sponsor |

A disabled or deleted person's tokens are left out: they're dead already, so there's nothing to
fix on them. A person's checkup is their own tokens' and the ones they sponsor: it's their attention list. The
hourly look for new findings (`checkup_finding` on `access.alert`) leaves out `suspended` and
`review_due` (each is its own alert when it happens), and `no_sponsor`, `matches_nothing` and
`over_cap` (each would be news about every old token at once).

#### Stored findings

`narrower` costs a 30-day audit query per token, so the route doesn't work it out: the hourly scan
does, and the route answers what it kept, with `computed_at`. Every other finding is read live
from the grants and two counts (networks, machine clients), so a fix shows at once.

- The answer changed from a bare list to `{computed_at, tokens}` (2026-12, gap review 9), so that
  it can say how old its stored part is. Clients of the list read `tokens`.
- Each scan checks up to 200 recently used live tokens: never-checked ones first (and ones whose
  rules changed since their check), the most recently used of them first, then the ones checked
  longest ago. Every recently used token is checked within ceil(N / 200) hours, whatever N is.
- `checkup_findings` keeps one row per checked token: a stamp of the rules it was checked with,
  whether it's narrower, and its own `computed_at`. One write per scan replaces the rows of the
  tokens it checked, drops the rows of tokens no longer live, keeps every other row, and touches
  only the database.
- A stored finding is up to ceil(N / 200) hours old (an hour for up to 200 tokens). That's safe:
  it's advice about what to tighten, never an access decision (grants are still looked up on every
  request), and the answer says when it was worked out.
- The answer's `computed_at` is the oldest check among the tokens the caller sees (listed or not:
  a token left out was checked too), or `null` when none of them has been checked yet.
- A check counts only for a grant that's still live with the rules it was checked with: a
  revoked, expired or deleted token leaves the answer at once, and a tighten or any edit of its
  rules drops its `narrower` until it's checked again (first in the next scan).
- On a fleet the node that claims the hourly look (`checkup_scan` in the store, as the alerts'
  claim) scans and writes; the others only read.
- Before any scan has run (the first answer after an upgrade), `computed_at` is `null` and the answer
  is the live findings alone; one node (claimed for ten minutes) runs the first scan in the
  background.
- The list says when narrower findings were worked out ("As of 14:05"), and so does `roll token
  checkup`.

#### Key rotation

After a deployment-key rotation (docs/secrets.md, "Key rotation"), what roll-access keeps sealed
with `ROLL_SECRET_KEY` and never writes again is resealed under the new key, one step towards the
previous key being dropped (`roll-access/src/reseal.rs`, roll-keyring's shared sweep, as roll
apps', accounts' and code's): audit sinks' signing secrets and collector headers, MCP Events
webhooks' signing secrets, MCP tasks' results, and the MCP gateway's sealed values (upstream
credentials, roll's OAuth client secrets, stdio bridge bearers, hook secrets, people's tokens,
sign-ins under way, recorded calls). Every node may run it, a few pages of 250 a minute, each value
a compare-and-swap; only a node that seals with the new key does. Every node, rotating or not, also
writes a heartbeat each minute saying which key it seals with (`access:reseal:node:…` in
`reseal_cursors`). The checkup's answer says where it is to whoever sees every token (the operator,
an admin, a token of neither's): `reseal: {key, resealed: "all" | n, unopened, finished_at}` (`null`
without a deployment key; left out of a person's own checkup). `resealed: "all"` means a pass that
began after every node on the old key stopped being live (5 minutes after its last heartbeat) found
nothing roll-access keeps still under the previous key; `unopened` counts values no key this node
holds opens. It isn't, on its own, a sign that `ROLL_SECRET_KEY_PREVIOUS` may be dropped:
roll-access also keeps values it reseals only when they're written again (its audit chain head, its
digest and MCP Events keys), and other products keep their own. docs/secrets.md, "Key rotation",
says when that's safe.

### New networks

A token used from a network it hasn't been used from before is told where approvals go (GitHub
and Google mail a sign-in from somewhere new): a leaked token is used from somewhere new.

- A network is an address's /24 (IPv4) or /48 (IPv6), so one office or one pool of runners is one;
  an IPv4 client on a dual-stack listener (`::ffff:a.b.c.d`) is its IPv4 network.
- Its first network is where it starts, and isn't news. Once a token has been used from five
  (`ROAMING`: CI runners, phones), it roams; the message about the fifth says that's the last.
- Each node writes a token's use at most once a minute per network, so a new network is seen on its
  first request, and the row that's inserted decides what's new (two nodes tell one new network
  once). The token's page lists its networks with when each was first and last seen
  (`GET /v1/access/tokens/{id}/networks`); one unused for the log's days is forgotten.
- Names in these messages, and in the daily expiry list, are plain text: markup a person or an
  OAuth client put in a name (Slack's `<!channel>`, Discord's `[label](url)`) is dropped, and Slack
  text is escaped.

### Unusual behaviour

A token or an agent's grant that does something it hasn't done in its last 30 days, or does it far
more often than it does, is unusual (`roll_access::unusual`), as Zenity watches an agent's execution
paths, Lasso's intent deputy weighs what an agent does against what it's for, and Entra's
Conditional Access weighs an agent's risk. roll learns each grant's own pattern from what it ran.

- **What's unusual.** A request the grant's rules allow is unusual when it's the grant's first use
  in 30 days of a product, of an action on a product (its first `delete` on postgres), or of an
  upstream MCP server's tool (`<upstream>/<tool>`); or when today's count of the action (this
  request included) reaches 10 times the grant's median day of it over the window, and at least
  100. A day it didn't use the action counts as none, so 100 deletes in a day from a token that
  deletes a few a week is a spike.
- **Always an alert.** One `unusual` alert on the operator's feed (`GET /v1/access/alerts`, MCP
  Events' `access.alert`), and on its person's for their own token, per grant, kind (`product`,
  `action`, `tool`, `spike`) and UTC day, on any node: `{grant, name, unusual, product, action,
  tool?, today?, median?, threshold?, why, asks}`.
- **Asks with the policy's `unusual: "ask"`.** The request asks a person first, as the flow guard's
  do: its approval has `unusual` (why), its summary starts "unusual:", and the audit row's decision
  is `ask (unusual)`. Approving lets the same through for the rest of the UTC day; the run it
  approved joins the grant's month, so it isn't new tomorrow. It can't be remembered as a rule (the
  rules allow it already).
- **Who.** Tokens, OAuth connections, machine clients and workloads. An exchanged child (a
  sub-agent's token) counts toward its root's month and is judged by it, so a fresh child neither
  starts learning again nor hides what it does. roll's own work for a grant (an MCP Events
  delivery) is told about but never asks (it can't); a quiet probe whose answer reaches nobody
  isn't looked at.
- **Where it sits.** After the rules, the guardrails, quotas, `agents_ask` and the flow guard: it
  only ever turns an allow into an ask. A request the rules refuse is refused; one that asks
  anyway is in front of a person already; one the flow guard asks about asks once, as the flow
  guard's (and is still told as unusual).
- **`POST /v1/access/check`** reads the grant's month as the gate does: what's unusual is in its
  answer (`unusual`, the findings), and it's `ask` under `unusual: "ask"` unless a person let it
  through today. The what-if replays rows without it (a row's month then isn't kept): a token's
  allowed row is `may` when `unusual` changes ("What would change").

Decided 2026-12-04 (the safest option each time):

- **Alert only by default.** Asking is the policy's opt-in, and it only ever turns an allow into an
  ask: it never refuses and never widens anything. A pattern roll learned is a guess about intent,
  and refusing on a guess would break the agents it watches.
- **A week's grace.** A grant's first 7 days are its learning window, and so are the first 7 days
  after roll starts counting (an upgrade doesn't find every grant's every request new): nothing is
  unusual then.
- **People's own sessions are never unusual.** A person browsing roll is no anomaly; it's for
  tokens and agents' grants. A person's own token is a token, and is held.
- **The operator's own token is never held.** It has no grant (break-glass, as for the guardrails).
- **Counts come from what the gate already writes.** The audit writer adds a batch's counts per
  grant family, day, product, action and tool (`grant_usage`) after writing its rows, in its own
  thread: no new write on a request's path. The gate keeps each grant's month in memory for a
  minute per node (one read a minute per busy grant), counts what it lets through at once, and
  reads the month again before it asks anyone, so a person's yes on another node counts.
- **One alert per grant, kind and day,** claimed in the store (`unusual_told`), so nodes tell it
  once.
- **No values.** The alert, the approval's `unusual` and `/check`'s findings name the grant, the
  product, the action and the upstream tool, and counts: never a resource (a tool's resource
  carries its argument's value), a body or an argument.

### When a client changes

An OAuth connection is held for its person when its client says it's something other than what they
consented to (Permit's agent interrogation; `roll_access::client_change`): the agent was updated,
moved its redirects, or changed its keys or its look.

- **What's compared.** When a person consents, the connection remembers what its client said it
  was. For a client known by its metadata document, that's the document's `client_name`,
  `client_uri`, `redirect_uris`, `logo_uri`, `policy_uri`, `tos_uri`, `jwks_uri`, `jwks`,
  `token_endpoint_auth_method`, `software_id` and `software_version`. A key set, or any value
  longer than 2,000 characters, is kept as its hash. For a registered client, it's the name, URI,
  redirect URIs, `software_id` and `software_version` (RFC 7591), which its id carries. A
  connection made before this was kept remembers its client's name, URI and redirects, and takes
  the rest the first time roll reads the client again unchanged.
- **When roll sees the client.** roll compares when it reads a client's metadata document again:
  at a consent, or a refresh once the copy roll keeps is an hour old. It also compares when a
  registered client updates its registration (RFC 7592: `PUT
  /v1/access/oauth/register/{client_id}` with the `registration_access_token` its registration
  answered). A registered client's id is its registration, so a registration that says something
  new is a new client, and its person consents to it anyway. Only a kept client, one a person has
  consented to, can be updated. A document roll can't read at a refresh leaves the copy it has.
- **Held.** The connection's access tokens get `401 client_changed`, with the fields that changed
  and `approval`, the approval its person decides. They also carry `WWW-Authenticate: Bearer
  error="invalid_token"`, so an MCP client refreshes. Its refresh is answered `400
  client_changed` with the same approval, and the refresh token isn't spent. roll asks once per
  version of the client: a new approval, mailed to its person (to the admins for the operator's
  own connection; once every ten minutes per connection across nodes) and posted where approvals
  go. It waits a day, and the next use after that asks
  again. The connection can't step up while it's held.
- **Deciding.** The connection's own person, or an admin, approves or denies it on the approvals
  page, from chat, or through the approvals API and tools. The approval shows each field that
  changed with what it was and what it is now. Approving takes the client as it is now into the
  connection (the approval is `used`), and its tokens and its kept refresh token work again. An
  approval about a version the client has since moved on from is refused (409), and the next use
  asks about the new one. Denying revokes the connection. Neither is remembered, and roll's
  approval rules (two-person approvals) don't cover it: this is the person's own consent again,
  not a request.
- **Audit.** The ask, and the person's decision (`allow` or `revoke`), are rows of source
  `oauth` with method `CLIENT`. Their `args` hold `changed`, the field names only, and `by` for
  the decision. Never a value.
- **The token's page.** A held connection's grant carries `client_changed: {fields, was, now}`,
  public metadata only. The dashboard shows "Changed since you consented" with each field's old
  and new value, and a link to the approval.

Decided 2026-12-03 (safest):

- **Ask, never revoke on its own.** A client update is usually legitimate (a new release), and a
  revoke would leave the person to sign in again for nothing.
- **Only public metadata is shown**: field names, and values from the client's own metadata
  document or registration. Never a secret, and never a value that isn't in public metadata.
- **`software_version` counts.** That's "the agent was updated", and the person approves once per
  version.
- **`logo_uri` or `policy_uri` alone still asks**, since a client could swap its identity's look.
- **Holding doesn't revoke the refresh token.** The refresh token works again after approval.
- **A registration access token is derived from the client's id** (under the key every node shares,
  so registration still stores nothing) and doesn't rotate. All it lets anyone do is change what
  the client says it is, which holds its connections for their people. It's no more than
  registering a lookalike client would give.

### What would change

`POST /v1/access/simulate` (`roll access simulate`, the MCP tool `access_simulate`, the "What would
change" panel on a token's editor, and the review every access policy edit goes through on the
dashboard) replays the last days' requests against
a proposed change, as GCP's Policy Simulator replays recent access. The change is one of:

- a token's new rules (`token` and `rules`): its rows, and its children's (tokens exchanged from it
  are honoured only while its rules cover theirs);
- a policy change (`policy`): any of `never`, `agents_ask`, `flow_guard` and `unusual` (the other
  fields stay as they are), held to `PUT /v1/access/policy`'s checks: everyone's rows. A list's
  entries (`never`, `agents_ask`) are added to the policy's, one it has already not twice; with
  `replace: true` the lists replace the policy's (how a removal is replayed). `flow_guard` and
  `unusual` are one value each, so they replace. The answer says which (`lists: "added"` or
  `"replaced"`), and so does `roll access simulate --policy <file>` (`--replace`);
- an upstream tool's pin (`upstream: {id, tool, action?, constraints?}`): the calls of that tool, at
  its new action, or `constraints: true` when its constraint sets would change.

`days` is the window (1 to 90, default 7) and `max` the most rows read (1 to 20,000, default
5,000), newest first. Each row is decided twice, as the rules and policy are now and with the change,
at the row's own time (rules' windows, `agents_ask`'s hours), and each row whose decision differs is
listed: `{audit_id, at, grant, user?, route, product, resource, action, was, would_be, rule_was,
rule_would_be, also?}` (`user`: a person's session's row). A route that also writes another
product's resource as the caller (apps' deploys writing roll secrets, "A deploy writes roll secrets
as its caller") lists that write as `also: [{product, action, resource, was, would_be}]`, and a row
whose only change is there is listed too (its `was` and `would_be` the same, counted in `gained`,
`lost` or `may` by the write). Its row keeps no environment, so `resource` is
`<project>:<folder>`, and a change to rules about that product's environments makes it `may`. Then `totals: {replayed, changed, gained, lost,
may, skipped}` and `capped` (more rows than `max` in the window), and for a policy change `lists`. `skipped`: rows with nothing to
decide them by any more (a deleted token, a route no row classifies).

**Deciding as the gate.** Both decisions are `Access::decide_as_gate`'s (`roll_access::decide`),
the function `POST /v1/access/check` answers with: the catalogue row and the action, the target,
the grant's standing (revoked, expired, idle, a decoy: refused) and the tokens it was exchanged from,
its temporary rules (those the policy's approval rules now ask again), a person's token within their
session (D19), the guardrails (admins too unless `exempt_admins`), `agents_ask` for an MCP call, a
session's "never asks", "ask for anything else", argument constraints from a tool call's
`arguments`, and unusual behaviour (`/check` only, from the token's month as it is now; a replay
leaves it out), and what the route also writes as the caller in another product (`also`, decided as
that product decides it inside the request: `allow` or `deny`, never `ask`). A request's own row is replayed as that one check: a copy's or a link's reveal is a row
of its own. The gate (`evaluate::judge`) keeps what only a request that runs has: audit rows,
approvals asked, quotas charged, the flow guard's marks.

It matches `/check` and the simulator, not every refusal of the live gate. What only a live request
carries isn't decided here: the flow guard (a request's marks and destinations), the grant's
`ip_allow` (no address), DPoP proofs and a token's audience (`mcp_only`: no credential is
presented), the request limit, and an approval's wait. So a `yes` here is the gate's rules saying
yes; the live request can still be refused for one of those. A product's pre-check
(`Access::acting_may`, roll apps' rollback with its data) decides this way too, as an agent's when
the request it acts for was one (`roll_auth::AgentCall`), and the call it then makes still goes
through the gate. So does what's asked every minute about a token that has something open
(`Access::would_let_in`; "What's open asks again") and about an upload once it's there
(`Access::still_lets_in`; "An upload asks again"), which reads the `ip_allow` too, and the secret it
was opened with (one that was rotated away is a no, and so is an access token whose client has a new
credential since): a no ends it, and an ask does unless a person said yes when it opened, or it's for
a quota or unusual behaviour. That yes was for opening it: one "for 1 hour" doesn't end what was
opened in that hour. A token past its own end is told apart (`LetIn::RanOut`, with when that was),
and only when nothing else is wrong with it: its rules, its person, its addresses and the token it
was exchanged from are asked as if it hadn't ended.

A lookup that fails is neither a no nor a wrong project. When the product couldn't say which project
a resource is in, what an environment is or whether it's protected, the gate answers 503
`unavailable` unless the rules allow the request whatever the answer, and a client tries again.
Here too: these decisions are an error then, not a refusal. Roll apps doesn't say so yet when it
couldn't: theirs reads as unknown, so a rule that asks for unprotected ones doesn't match, and the
request is refused. An id with a NUL in it
(`%00`) is nobody's, and isn't looked up.

Decided 2026-12-03 (the safest choice each time):

- **Read-only.** It changes nothing and charges no quota: a quota isn't replayed at all (a day's
  count is what that day's requests made, and the change would have changed them), so a row is
  decided as if under its quota.
- **Admin only:** `admin` on `access`. A replay reads every grant's recent requests, so a token
  below that, or a person who isn't an admin, is refused (403); a person's own token never reaches it.
- **No values in answers:** ids, routes, resources, actions and the rules that decide. Never a body,
  a value or an argument (an MCP call's row keeps its arguments; the answer never repeats them).
- **One evaluator:** the replay and `/check` call the same function, so their answers can't drift
  from each other or from the gate's rules; the live gate adds the request-only checks above.
- **What a row didn't keep is `may`.** An audit row keeps the route, the resource and the action,
  never the body, the environment or folder a path or body named, a secret's key, or a call's
  arguments. When a rule, guardrail or agents' ask that reads one of those (`environments`,
  `unprotected`, `paths`, `keys`, a constraint set) is about the row's product and action and the
  change touches it, the row is `would_be: "may"` (with `rule_would_be: null`), never gained or
  lost. So is an agent's call that could send data out when `flow_guard` changes: the guard reads
  what the token read in the hour before, which no row keeps. So is a token's allowed request when
  `unusual` changes: whether it was unusual reads the token's month before it.

#### A what-if before every policy save

From a 2026-12-05 review of a new person's first hour (docs/mcp.md's gap review 8): on the
dashboard, guardrails showed a what-if but `agents_ask`, the flow guard and unusual behaviour saved
the moment they were changed, and `roll access simulate --policy` replaced a list where the reviewer
expected the file's entries to join it. Decided 2026-12-05 (safest):

- **Every policy edit on the dashboard is reviewed before it's saved, in one shared step.** Each
  control of the access policy (lifetimes, approvals, agents through MCP, the flow guard, unusual
  behaviour, agents' asks, guardrails, OAuth clients) opens the same review (`PolicyReview`) instead
  of saving: what the edit changes in words, and the what-if of it. Nothing is written until Save
  there; Cancel leaves the policy and the fields as they were. Why: a setting that changes how
  requests are decided shouldn't take effect on a stray click, and one step everywhere is one
  thing to learn, with no page left behind.
- **Save waits for the what-if's answer.** When the edit touches what requests are decided by
  (`never`, `agents_ask`, `flow_guard`, `unusual`), the replay runs as the review opens and Save stays
  off until it has answered; if it fails, the review says so and offers to try again rather than
  saving blind. Settings the replay doesn't decide (lifetimes, approvals, MCP connections, OAuth
  clients) say there's nothing to replay, and save from the same review. Why: "never applied
  without the preview" is the point; the evaluator is the one `/check` and the gate use, never a
  second one in the dashboard.
- **`roll access simulate --policy` adds; `--replace` replaces.** A file's `never` and `agents_ask`
  entries join the policy's lists (one already there isn't added twice), and the output's first line
  says so; `--replace` makes the file's lists the policy's, which is how removing an entry is
  replayed. The route takes the same `replace` (the MCP tool's `replace` argument), and the
  dashboard sends whole edited lists with `replace: true`. Why: a file naming one new guardrail
  meaning "drop all the others" surprised the reviewer, and a what-if that quietly removed
  guardrails would look safer than the change really is.

### Who can do X

`GET /v1/access/reach?product=&resource=&action=` (`roll access who-can <product> <resource>
<action>`, the MCP tool `access_who_can`, "Who can…" under "Rules for your team") answers every
principal that can do one action on one resource, as GCP's Policy Analyzer, AWS IAM Access
Analyzer and OpenFGA's ListUsers do. The token list's `?product=&resource=` lists only the tokens
whose rules name a resource; this one is what the evaluator decides.

- **How it decides.** The resource is built as the gate builds it for that product's routes
  (`Access::resource_with`: its project and the other projects it's in, its environment and
  whether it's protected; for people and their tokens, a canvas counts only where it trusts), and
  each principal's rules are asked `Scope::outcome` on it. Nothing matches a rule by hand.
  `resource` is the product's own id (`owner/repo` for code, `queue:emails` for tasks); left out,
  the question is about the product as a whole. `environment` names an environment (secrets',
  apps'; a preview's own is always `preview`) and `index` a part (search's indices, secrets'
  encryption keys, an upstream's tools). A secrets folder or key isn't asked about: roll secrets'
  own reach (`secrets_reach`) answers that.
- **Who is there.**
  - Grants the gate honours now: scoped tokens, OAuth connections (consented or not), machine
    clients, enterprise apps' connections and workloads. Revoked, expired, pending, not started,
    idle past the policy, decoys and connections of a client the policy no longer lets connect are
    left out. A token with "ask for anything else" is there as `ask` with no rule.
  - A person's token is decided as the gate decides it: as the operator's, narrowed, for an admin;
    for anyone else only on what a person's token can reach (`USER_REACH`), and on a member product
    only where their session allows it too. Its person can't sign in: it's left out.
  - People, through their sessions (their memberships and groups' roles, and what they own
    themselves), on member products: the people with a role in the projects the resource is in,
    and its owner. Each says the project and role that give it (`{"own": true}`: their own). Other
    products decide a person's own reach themselves (roll code's owners), and the answer says so
    (`people`).
  - roll's admin accounts (they act as the operator), the operator's token as one line, and on the
    MCP gateway `everyone` for an upstream that takes each person's own sign-in.
  - A guardrail ([Guardrails](#guardrails)) that refuses the action there leaves out everyone it
    binds (everyone but the operator's token, and admins under `exempt_admins`), and the answer
    names it (`never: {index, text, entry}`): who can is who can, so a principal it refuses isn't
    listed as one that could. An agents-only entry leaves nobody out (their API calls still can)
    and is named as `agents_never`.
- **Each line** has `kind` (`operator`, `admin`, `person`, `everyone`, `token`, `oauth`,
  `machine_client`, `enterprise_app`, `workload`), `id`, `name`, `user` and `handle` where a person
  is behind it, `outcome` (`allow`, or `ask`: a person approves each request), `rule` (the first of
  its rules with that effect), `role` for people, `expires_at` and `last_used_at`. Lines are by
  `id`; `limit` (100, at most 500) and `after` (the `next` the page before gave) page them.
- **Who may ask.** It names every principal that can, so it's `admin` on the access product, as
  roll secrets' own reach is. `seen` says how much of it an answer is:
  - `everyone`: the operator and roll's admins.
  - `project`: a person who is an admin or owner of a project the resource is in, on a member
    product. Beside their own lines, the people who reach it through that project's roles and
    their tokens and connections, and the grants that are the project's own (every rule names only
    the project or this resource, whoever made them). Each says whose it is, `allow` or `ask`, when
    it ends and when it was last used, anywhere. A token's name and rules can be about its
    person's other projects, so they're there only for the project's own. The others are
    `private: true` and say the `role` their person has here instead (an agent at work on the
    project's own rules keeps the rule, not its name). A token of theirs sees this only where it
    has `admin` on the resource itself.
  - `own`: anyone else, their session and their tokens.

  In a `project` answer `outside: true` says that somebody reaches it some other way (another
  project it's in, a token for more than this project), never who or how many. roll's operators
  always can and aren't listed there.
- **What it costs.** One read of the unexpired grants and one pass over them, the policy read
  once, and per person in the resource's projects one read of their memberships, their session
  built once: O(grants + rules + members). With 30,000 grants (10,000 live tokens, the store's
  cap on them, and 20,000 revoked) one answer took about 150 ms in a debug build on a loaded machine
  (load ~30; 2026-12-01).

## Narrowing a token for a sub-agent

An agent that hands work to a sub-agent gives it a **child** of its own token: rules within its
own, for an hour at most, revoked with it. Making a token through `POST /v1/access/tokens` needs
`admin` on `access`, which an agent never has; this needs nothing but the token itself, as AWS STS
session policies, GCP's downscoped tokens and GitHub App installation tokens let a holder mint a
narrower credential. It's RFC 8693 token exchange at the token endpoint, the form MCP's drafts
point to for delegation.

```sh
curl -s https://api.roll.sh/v1/access/oauth/token \
  -d grant_type=urn:ietf:params:oauth:grant-type:token-exchange \
  -d subject_token="$ROLL_TOKEN" \
  -d subject_token_type=urn:ietf:params:oauth:token-type:access_token \
  --data-urlencode 'rules=[{"product":"code","resources":[{"id":"acme/site"}],"actions":{"read":"allow"}}]' \
  -d expires_in=1200
# {"access_token":"rlt_…","issued_token_type":"urn:ietf:params:oauth:token-type:access_token",
#  "token_type":"Bearer","expires_in":1200,"grant_id":"tok_…"}

SUB=$(roll token narrow --rules rules.json --minutes 20)   # the same, with ROLL_TOKEN or `roll login`
```

- **The request.** `subject_token` is the caller's own `rlt_` or `rlo_` token (a DPoP-bound one
  with a proof by its key, which binds the child too; "DPoP: tokens bound to a key"). `rules` is the
  child's rules as JSON (a token's own rules when left out); `scope=read-only` keeps only their
  reads, and any other scope is `invalid_scope`. `expires_in` is 1 to 3600 seconds (3600 when left
  out). `resource` (or `audience`) is roll's API or its MCP server; the MCP server's makes the
  child for that server only, as is the child of a token that is. `name` names it (default: the
  parent's, "(narrowed)"). `ask_otherwise=true` asks a person for what its rules don't allow, only
  when the parent does. `actor_token` is refused: a child acts as its parent's person, one token
  for one person, so there's no second party to name. No client authenticates: the subject token
  is the credential.
- **The answer** is RFC 8693's (`access_token`, `issued_token_type`, `token_type: Bearer`,
  `expires_in`) and the child's `grant_id`, with no refresh token: a sub-agent that needs more time
  asks its parent for another child. Refusals are OAuth errors: rules wider than the parent's
  `invalid_scope`; a subject token that isn't live, is a rotated secret in its grace, is a
  workload's, is used from an address its allowlist doesn't hold or belongs to a person who's gone
  `invalid_grant` (a decoy also tells its owner, as any use does).
- **The child** is a scoped token (`rlt_`) of its own:
  - its rules are within the parent's own (`Scope::covers`, never what an approval allowed the
    parent for a while), as a token that makes tokens is held ("Managing grants");
  - it never asks for anything else unless its parent does;
  - it ends after an hour at most, and never after its parent. An hour is an OAuth access token's
    life: long enough for a sub-agent's task, short enough that a lost child is gone without anyone
    revoking it, and a longer task exchanges again;
  - it acts as the parent's person (`user`), within their session as the parent does, with the
    parent's addresses and request limit;
  - it isn't consented (only a person's own sign-in is), and `created_by` is
    `exchange:<parent grant id>`;
  - it meets the token policy and each product's cap (`meets_policy`, `within_cap`), and doesn't
    wait for an admin: the policy's `approve_people` approved its parent, and it does no more;
  - it counts toward the person's 100 live tokens (and everyone's 10,000) while it lives, an ended
    child freeing its place at once (it's never revoked by hand, so it would hold one for good), and
    a token holds at most 20 live children: a fan-out of sub-agents, never the person's whole room.
    A token exchanges at most 60 times a minute per node.
  - Each child has its parent's request limit of its own: 20 children of a token limited to 60 a
    minute may make 60 each.
- **Its lineage.** A child of a child is allowed, two exchanges deep at most (an orchestrator, its
  workers, a worker's tool); one more is `invalid_grant`. Deeper chains add nothing a wider fan-out
  can't, and each lookup of a child walks its ancestors.
- **Revoking.** Revoking a parent revokes its children, and theirs, in the same write: by the
  operator or a person, in a bulk cut-off, as a leaked secret, or by its client (a refresh token's
  RFC 7009 revoke, or one used again). The child's own token revoked at
  `POST /v1/access/oauth/revoke` (RFC 7009) revokes it and its children, so a parent ends a
  sub-agent's token when the sub-agent is done. Beyond that, a child is honoured only while each of
  its ancestors is (live, started, approved, not a decoy) and still covers its rules: a parent
  narrowed, expired or stopped any other way stops its children on their next request. Children of
  a machine client's or connection's grant follow the grant, not the access token they were
  exchanged with: revoking one access token ends only it, and what it opened.
- **Audit.** The exchange is a row on the parent's grant (`decision: exchange`, the child as its
  `resource`, `args: {child, created_by, rules, expires_at, depth}`, never a token); the child's own
  requests are rows on the child's grant, whose `created_by` names its parent. Ended children are
  pruned with the audit log's days, as OAuth connections are.
- **MCP.** There's no tool for it. Its answer is a credential, and a tool's answer goes into the
  model's context and transcript, where a token mustn't be; the sub-agent's harness gets it through
  the CLI or the HTTP route above and passes it on as an environment variable, the way a token
  reaches an agent today.
- **Tests:** `roll-access/tests/access.rs::a_token_narrows_itself_for_a_sub_agent` (narrower and
  held to it, wider refused, never past its parent, two deep at most, revoked with its parent);
  `roll-cli/tests/token.rs::a_token_from_the_cli_is_held_to_its_rules` (`roll token narrow`).

## Testing access as code

Rules widen by accident: a `*` where one project was meant, `allow` where `ask` was. A file of
tests says what tokens must and must not be able to do, and `roll token test <file>` asks roll
for each decision. Any that differs exits 1, so a change that grants too much fails in CI
before it's applied (Tailscale's ACL `tests`, AWS Access Analyzer's `check-no-new-access`).

```yaml
# access-tests.yaml
tokens:                       # rules nobody has made a token with yet
  agent:
    rules:
      - product: postgres
        resources: [{ project: prj_x4k9 }]
        actions: { read: allow, write: allow, delete: ask }
    ask_otherwise: false      # optional

tests:
  - name: the agent reads its project's databases
    token: agent              # a name under tokens, a token's id (tok_…), or self
    method: GET
    path: /v1/projects/prj_ab12
    expect: allow             # allow, ask or deny
  - name: the agent asks before it deletes one
    token: agent
    method: DELETE
    path: /v1/projects/prj_ab12
    expect: ask
  - name: the deploy token can't run SQL that writes
    token: tok_7Qm2           # a token in use, by its id
    method: POST
    path: /v1/endpoints/ep_ab12/query
    body: { sql: "delete from orders" }
    expect: deny
```

Run with the operator's token, after someone changes `delete: ask` to `delete: allow` in that
file's rules:

```
$ roll token test access-tests.yaml
      TEST                                        TOKEN     EXPECT  GOT    ROUTE                          RESOURCE
pass  the agent reads its project's databases     agent     allow   allow  GET /v1/projects/{id}          prj_ab12
FAIL  the agent asks before it deletes one        agent     ask     allow  DELETE /v1/projects/{id}       prj_ab12
pass  the deploy token can't run SQL that writes  tok_7Qm2  deny    deny   POST /v1/endpoints/{id}/query  -

2 passed, 1 failed
Error: 1 of 3 access tests failed
$ echo $?
1
```

Each row is roll's answer: the decision, the route the request matched and the resource it's
about (only one the rules reach: a denied request names none). A test with no `name` is shown
as its request.

- The file is YAML (JSON is YAML too). It's read strictly: a key it doesn't know, a decision
  that isn't `allow`, `ask` or `deny`, a `token` that is neither `self`, a `tok_…` id nor a name
  under `tokens`, and a file with no tests are errors before anything is asked. A test is
  `token`, `method`, `path` and `expect`, with `name`, `body` (when the decision reads it: SQL,
  a copy) and `headers` (`x-roll-project` on a create) optional.
- Every test is one `POST /v1/access/check`. The evaluator is the only judge: the command
  matches no rule, route or resource itself, so a test can't pass in the file and fail at the
  gate. Rules under `tokens` go to roll as written (`rules`, `ask_otherwise`): roll reads them
  as it reads a new token's, and a mistake in them fails the tests that use them with roll's
  reason.
- Nothing is run, made or changed: the requests aren't sent, and proposed rules aren't stored.
- A decision is about what exists: a path names a real resource, and roll resolves it (a
  database's project, a service's environment) as it would for the request. Run the file against
  the roll the rules are for.
- Who may ask what is `check`'s rule: any credential asks about itself (`token: self`, the
  credential the command runs with: `ROLL_TOKEN`, or `roll login`'s; the operator's own is always
  `allow`); the operator (or a signed-in person, for their own tokens) asks about a token by id; the operator asks about
  any `rules`; a token asks only about rules within its own, as it could only make such a token.
  So CI needs no operator token to test proposed rules: a token whose rules cover them does.
  A person's `rules` are decided as their own token's would be, held within their session.
- A failed test prints roll's reason beneath its row when roll gives one; a test roll wouldn't
  answer (no such token, rules wider than the caller's) fails with that refusal as its `error`.
  `--json` prints `{passed, failed, tests: [{name, token, method, path, expect, pass, decision,
  product, action, resource, route, why, error?}]}` and exits the same way.

In Terraform, the same question is `data "roll_access_check"`: a plan asserts a decision in a
`postcondition`, on the rules it's about to give a `roll_token`, and fails before anything is
applied. The provider (`sdk/terraform-provider-roll`, its README) manages tokens (`roll_token`,
`roll_secrets_token`), machine clients (`roll_machine_client`), this policy
(`roll_access_policy`) and the MCP gateway's upstreams (`roll_mcp_upstream`; reviewing and
curating their tools stays a person's).

`roll_access_policy` takes over every setting of the policy, since `PUT /v1/access/policy` replaces
it whole: one left out of the file is off, and roll's reading of each is read back, so a setting
changed outside Terraform shows as drift. Access reviews are `reviews_every_days`; their `since`
stays roll's, so an apply that keeps them on never restarts their clock. roll-access's
`tests/terraform_policy.rs` fails when the policy gains a setting the provider doesn't take over, as
access reviews once were (turned off by every apply, unseen). Destroying the resource writes
nothing: roll's policy stays as last applied, guardrails and reviews on, since a destroy is also a
moved state or a renamed resource. Turning a setting off is a change in the file, applied first.

## Revoking at once

An incident's cut-off revokes many tokens in one write: `POST /v1/access/tokens/revoke {ids, why}`
(the operator's; at most 500 ids) revokes every listed token or none (an unknown id refuses the
lot), puts `why` on each (`revoked_why`), and writes an audit row per token naming who and why.
roll secrets' reach chooses the ids (the tokens and identities that can read a folder) and calls
`Access::revoke_many` in process; roll-access never matches scopes a second way for it. That's
`POST /v1/secrets/projects/{project}/environments/{env}/reach/cut-off` (docs/secrets.md, "Cutting
it off"), a project admin's: it revokes only the tokens reach lists for that folder, as its caller
sees them, 500 a call, and of those only the ones whose every rule names that project alone. A
token that reaches beyond it (the operator's `*`, another project) is left to the operator and
listed as `skipped`; the operator's cut-off revokes them too.

## Cutting a person off

An admin can cut a person off at once without disabling them (a stolen laptop, a phished
password), as Okta's `DELETE /users/{id}/sessions?oauthTokens=true` does: `POST
/v1/access/people/{user}/revoke {why, sessions?}` (the operator's, or a roll admin's; never a
token's, and no MCP tool: wiping someone's credentials is a person's call). In one roll-access write
it revokes every live token, `roll login`, OAuth connection and machine client the person owns, and
what was exchanged from them (each one's secrets gone, `why` on each), and closes every pending
approval of theirs (each card saying an admin cut its person off), and records when
(`person_cut_offs`, kept a day; a second cut-off moves it on). Other products' nodes read it
(`Store::cut_offs_since`, roll apps' pass every 30 seconds, from its oldest open shell or command or
its start, whichever is later) and end what the person opened before it, whichever node took the
call, one without that product included. Workload tokens aren't touched:
they end on their own within minutes. Then, outside the write, the hooks rolld registers
(`Access::on_person_revoked`) end the rest: their sessions on every device (roll accounts' sign out
everywhere; `sessions: false` keeps them), their own sign-ins to the MCP gateway's upstreams
(each a `drop` by the admin, the authorization server told, as offboarding does), and their roll
code owner is cut off as a disabled person's is (`Code::suspend_owner`): its tokens are deleted,
then each of its agent machines is revoked, so its link closes and its `rlm_` token and per-command
`rlg_` grants stop (the daemon and its data stay on the person's computer; docs/code/agents.md,
"Machines"), and every chat identity they linked (Slack, Discord) is unlinked, so a chat
user still signed in elsewhere presses no card as them (docs/code/chatops.md, "Other products'
cards"). Their SSH keys are removed (roll apps' SSH listener signs in with them; their
security log names the admin), and what they hold open in roll apps ends: shells, commands
(`ssh`, `scp`, `rsync`), tunnels, dashboard terminals and SSH connections, at once on the node that
cut them off (when it runs roll apps) and within 30 seconds on every other, by roll-access's record
(docs/apps/README.md, "Plain SSH, scp and rsync"). A node ends what was opened up to 30 seconds
before the request that opened it came in (a margin for a forward to the service's owner and for
clocks between nodes), so a terminal opened within 30 seconds after a cut-off that kept the
person signed in (`sessions: false`) ends too: open it again. Each revoked grant gets an audit
row naming who and why.

What they have open in every other product (a page's live news, a followed log, a preview's port on
a laptop) ends at once on the node that cut them off and within about a minute on every other
("What's open asks again", below), or within that minute everywhere when their sessions were kept.

Revoking one of a person's sessions, or their signing out, isn't this. It ends what was opened from
that session, normally within about a minute ("What's open asks again"), but not what they opened from
another session, with a token or over SSH. To end that too, cut the person off. Neither takes back what they copied: after removing
somebody you don't trust, restart the services they had shells in and change their secrets.

It answers `{user, ended: {tokens, connections, machine_clients, approvals, sessions?,
upstream_sign_ins?, code_tokens?, machine_links?, chat_links?, ssh_keys?, apps_sessions?}, revoked: Grant[]}`
(each `?` is there when this node runs what it counts; `apps_sessions` counts what ended on this
node), and it's idempotent: a second call revokes nothing more
and answers 200 with zeros. A hook that fails answers 502 `incomplete`, naming what didn't end,
after everything else did; calling again finishes it. Their account stays on, so they can sign in
again and make new tokens: disable them (docs/accounts.md, "Offboarding") to keep them out. People
in the dashboard lists each person's tokens and connections (`GET /v1/access/tokens?user=`) beside
"Sign out and revoke everything"; the CLI is `roll access people revoke <user> --why …`.

## What's open asks again

The gate decides a request once, when it comes in. An answer that goes on (`text/event-stream`: a
page's live news, a followed log, a terminal's screen) and a WebSocket outlive that, so about every
minute the gate asks again whether it would still let in whoever opened them
(`crates/roll-auth/src/stay.rs`, right inside the gate; `crates/rolld/src/stay.rs` answers). A no
ends them, whichever product's they are.

- **A person**: their session still works (not signed out, revoked, or past its end), from an
  address their company allows, and their roles still reach the route. Roll code decides who reads a
  repo or an owner's agents by itself, so it's asked by opening the same stream again as them. What
  roll's admin opened ends when they aren't one any more, whatever they may still read: it shows
  what an admin sees.
- **A token or a connection**: it still works, with the secret it came with, from an address on its
  list, and its rules, its person's and those of what it was exchanged from still reach the route.
  A used up quota ends nothing, nor does the yes it was opened on having gone, nor an OAuth access
  token's own hour. A token past its own end does.
- **A token of roll code's own** (an owner's, a bot's), which goes past the gate: a stream it opened
  is asked about by opening it again with the same token.
- **A call** (anything but a GET: a tool's call over MCP, whose answer is a stream) mostly has an end
  of its own. Only whether the session or the token still works is asked. A token that ran out in the
  meantime ends it an hour after it began at the latest.
- **No answer isn't a no**: it's asked again after 20 seconds. But three minutes after the last yes
  it ends.
- **The same thing open in several tabs is one question a minute**, for one person or token at one
  address. The questions are spread over the minute: at most 8 at once on a node, and 2 to each other
  node that owns what's asked about. So a node that hangs ends what only it can say, not what others
  have open. While there's no place to ask, the last yes holds for ten minutes at most.

**What people work in** in roll apps (a shell, a command, a tunnel, a dashboard terminal, a followed
log) is held to the same, and cut less readily:

- what was taken away ends it within the minute: a token revoked, rotated away or narrowed so that no
  rule reaches the service, a session signed out, a role lost, a person cut off. So do rights that were
  for a while when that's over: a rule's hours, a temporary rule, an elevation; and a bot's turn when
  the token that asked for it runs out;
- a token that only ran out ends it an hour after it was opened, not at once;
- while there's no answer, the last yes holds for ten minutes.

Whoever has it open is told why in a sentence: a shell's last line, a command's error (never an exit
code of its own), a tunnel's last message, a followed log's last line. For all but a followed log the service's
activity says once that it was ended (`access.ended`): whose it was, what it was and where, never what
ran in it. A
dashboard terminal's shell itself goes on without a viewer until it has been idle for ten minutes.

An event stream just ends: a client that asks for it again, as the dashboard does, is told by the
gate why not. A WebSocket says it in its last message, which `roll preview forward` and `swap`
print. On several nodes the one the client is connected to asks about an event stream, and the one
that holds a WebSocket about that.

What isn't asked about here:

- the workspace's live feed and the link of roll secrets' gateway, which ask by themselves
  (docs/workspace.md, "The live feed"; docs/secrets.md);
- what a product's own credential opened: a queue's or Redis' over HTTP, a stream's API key, a
  machine's link;
- what a visitor of a preview or an app has open there, a WebSocket too: it never passes this gate;
- the operator's own token, which only changes when rolld starts again;
- an answer that only takes long: a file, a git clone, an image, an exported log. It has an end of its
  own, so it's let go on. What's told apart is the answer's type: only `text/event-stream` and
  WebSockets are asked about.

## An upload asks again

The body of a request can take minutes, or hours. The gate decides it when it begins, and it's asked
about once more when all of it is there, before anything is done with it (`roll_auth::stay::still`;
`Access::still_lets_in`): a deploy's archive, files for a service's instance or a sandbox, and files
for a preview's service. On a fleet the service's owner asks.

- **What was taken away meanwhile counts at once:** a token revoked or rotated away, narrowed, or
  used from an address its list doesn't have now; a session signed out; a role lost; an admin who
  isn't one any more. Nothing is deployed or written, and what arrived is deleted. The answer is 401
  when the token or session is gone, 403 when they may just not do this any more. What the product
  asks for itself (reveal on production) is asked of their rights as they are now.
- **What's only limited in time counts as when the upload began, for an hour at most:** a token's
  end, a rule's hours, a temporary rule, a time-boxed elevation. After an hour it's asked with the
  time as it is. An elevation somebody ended is taken away, not lapsed. So is a session: one that
  ended by itself is a no too.
- **To stop a token, revoke it.** One whose end is moved to now looks like one that ran out: what it
  began goes on for up to an hour. Disabling, re-keying or deleting a workload identity, deleting its
  project and cutting off what reaches a secret also revoke logins of the last hour that ran out.
- **An approval was for this very request**, and a used up quota refuses nothing here. An approval
  "for an hour" that's withdrawn while an upload it let in goes on isn't noticed.
- **No answer isn't a yes:** it's asked for half a minute, then the answer is 503 and nothing was done.

## Org admins

An org's owners and admins (docs/orgs.md) stop the tokens inside their org, so an org of 200
people doesn't wait on roll's one admin, after Entra's administrative units (an admin role scoped to
part of a tenant) and Agent ID's sponsors, who disable but don't re-enable
(`crates/roll-access/src/org_admins.rs`). Decided 2026-12-06 (safest; the stopping half only):

- **Inside the org** is a grant whose every rule, its temporary ones too, names only the org or a
  project in its namespace, and that asks for nothing else: the reading of a removal's revocations
  and roll secrets' cut-off (`roll_auth::roles::confined_within`). Which projects are the org's is
  the workspace's (a project's owner, never a canvas), read with the person's org role on every
  request (`Workspace::org_admin_reach`), never cached: losing the role ends it at once. A decoy
  or a workload login is never inside.
- **They list** them, whoever's, with `GET /v1/access/tokens?org={org}` (its name or `org_…`; the
  same pages and filters as the rest, not `kind=workload`; `access_list_tokens`'s `org`). The
  operator may ask too. Anyone else gets 404, as for an org they aren't in.
- **They suspend and revoke** them (`…/suspend`, `DELETE /v1/access/tokens/{id}`, the same tools),
  from their session or a token of theirs that may. A suspension's `why` is `org_admin`, `by` the
  admin; its owner or sponsor is told and may resume it, as a roll admin may. A grant reaching
  anything outside the org (another org's project, `*`, a product-wide resource) isn't there for
  them: 404, so they don't learn it exists.
- **Never more:** making, changing, widening, rotating and resuming stay with its owner or a roll
  admin (an org admin's resume is 403). An admin who can stop but not grant can't raise anyone's
  reach.
- **Audited:** each stop's row (source `access`) names the admin (`args.by`) and the org
  (`args.org`), a token's call included.
- The dashboard's org settings show "Tokens in this org" to its owners and admins, with Suspend
  and Revoke, never Resume.

Decided 2026-12-07 (safest): a token's owner or sponsor may resume an org admin's suspension, and
the owner is told who suspended it and why; revoking is the org admin's durable stop. Why: a
suspension is a pause; resumes only by a roll admin would bring back the one-admin bottleneck, and a
compromised owner is the cut-off's case (`POST /v1/access/people/{user}/revoke`).

## Sponsors, suspending and access reviews

After Entra Agent ID's sponsors and lifecycle workflows and Okta for AI Agents' owners: an agent's
credential that no person owns still has a person who answers for it, can be stopped without
losing it, and is looked at again on a schedule (`crates/roll-access/src/sponsors.rs`,
`store/sponsors.rs`).

### Sponsors

- **Who has one.** A grant no person owns: the operator's tokens (made with `ROLL_ADMIN_TOKEN`),
  machine clients and OAuth connections the operator made, and what those make
  (`Grant::sponsorable`: `user` is empty, not a workload's, not a decoy).
- **A person's own grant has none:** their tokens, their connections and machine clients, an
  enterprise app's connections (each acts as its person), and a workload's token whose identity a
  person set up. They already answer for it, and offboarding already ends it (it stops when they
  can't sign in). Decided 2026-12-03.
- **Naming one** is an admin's (`PUT /v1/access/tokens/{id}/sponsor {sponsor: "usr_…"}`, `roll token
  sponsor <id> <usr_…>`; `admin` on `access` in the catalogue, and the route takes only the operator
  or an admin's session: a person names who answers for a credential, never a token). The sponsor
  must be a person who can sign in now (400 otherwise); a person's own grant is a 409. The sponsor
  is mailed. Naming one starts its review's clock and resumes a grant suspended because its sponsor
  was offboarded.
- **New ones:** a token that a grant of no person's makes takes that grant's sponsor; one a person
  makes for no person would take that person (today a person's call always owns what it makes, so
  that's the rule for any later path). A grant made with the operator's token alone has no person
  to default to.
- **Existing ones** have none: the checkup says `no_sponsor` (fix `sponsor`), and the dashboard
  shows "no sponsor" on the token's row and page.
- **What a sponsor sees:** the grants they sponsor are in their token list, their token page and
  their checkup (their attention list), and their alert feed has those grants' alerts. Changing a
  grant's rules, rotating or revoking it stay the owner's and the admins'.

### Suspending a grant

- `POST /v1/access/tokens/{id}/suspend {note?}` (`roll token suspend <id> [--note …]`, the MCP tool
  `access_suspend_token`): any kind, a person's own tokens too. Kept whole (rules, secrets,
  connections, approvals), unlike a revoke, and resumable.
- **At the gate** it's refused with 401 `{code: "suspended", why, suspended_at}`, from its very next
  request: grants are looked up on every request. It's checked where a grant's standing is
  (`Access::standing`, `Standing::Suspended`), after revoked, expired and pending and before any
  rule, so it's never another decision. No `WWW-Authenticate` challenge: signing in again wouldn't
  help, a person resumes it. roll's own work for it (`roll_auth::Grants::grant`, `ActAs`, reach,
  token exchange, an exchanged child) stops too.
- **A request held for an approval** (the gate waits up to 55 s for a person) reads its grant again
  once the approval is decided, its standing and the tokens it was exchanged from as the gate does
  (`evaluate::still_honoured`), before the approval is used: suspended or revoked while it waited,
  it's refused with that 401 (`suspended`, or `invalid_token` for a revoked one) whoever approved
  it. A suspend or a revoke also ends the grant's pending approvals, and those of every token
  exchanged from it, in the same write (`store::end_approvals`): each turns `expired`, decided by
  `roll`, with why on its card (the dashboard's list, a chat card), so nobody approves what can't
  run. Resuming brings none back: the request is sent again.
- **Approved, it's decided again** as the gate would decide it now (`evaluate::decided_again`,
  through the one evaluator, `Access::decide_as_gate`), before the approval is used: its person as
  the gate finds them (disabled or gone while it waited: 401 `invalid_token`), then the guardrails
  and its rules as they are now. Only Allow, or Ask (the approval it waited on is that ask's), lets
  it through; a `never` added while it waited is 403 `policy_never`, rules narrowed 403 `forbidden`.
  An approval never lets through what changed while it waited.
- **Who:** an admin (`why: "admin"`); a person for a grant they own or sponsor, themselves or with a
  token of theirs (`why: "person"`); a token of no person's with `admin` on `access` for a grant it
  covers, as it may revoke it (counted as an admin's). Anyone else gets 404.
- `POST /v1/access/tokens/{id}/resume` (`roll token resume <id>`): it works again from its next
  request, and a sponsored grant's review clock starts again. A person's call, never a token's (no
  MCP tool): an admin resumes any; its owner or sponsor resumes a person's or an org admin's
  suspension, and its sponsor a missed review's. An admin's suspension and a sponsor's offboarding are an admin's to
  lift (403).
- Every suspend and resume is in the audit log (source `access`, decision `suspend` or `resume`,
  who in `args.by`); roll's own suspensions write a row with `args.by: "roll"` and why. The person
  who answers for it and didn't do it is mailed and gets a `suspended` alert.

### Access reviews

- **Opt-in:** the policy's `reviews: {every_days}` (1 to 365; off when left out). `since`, when
  reviews were turned on, is roll's: no review's clock starts before it, so turning them on finds
  nothing overdue at once.
- A sponsored grant's clock starts when it got its sponsor, was confirmed or resumed. Due
  `every_days` after that, its sponsor hears once (a `review_due` alert on their feed, `access.alert`,
  and a mail) and it's on their checkup (`review_due`, fix `confirm`).
- **Confirming** (`POST /v1/access/tokens/{id}/confirm`, `roll token confirm <id>`; its sponsor or an
  admin, never a token: a review is a person's word) starts the clock again.
- **Missed:** past due by a quarter of the period (the grace), it's **suspended**, why
  `review_missed`: a `suspended` alert on its sponsor's feed and the operator's, an audit row, and
  the admins and the sponsor mailed. Its sponsor confirming it, or anyone allowed resuming it, brings
  it back.
- Every node runs the pass hourly (`Access::review_scan`); one write decides, so nobody hears twice.

### Offboarding a sponsor

When a sponsor is offboarded (disabled, deleted, SCIM-deactivated: roll accounts' offboarding outbox,
docs/accounts.md), every live grant they sponsor is suspended in one write, why
`sponsor_offboarded`, each with an audit row and a `suspended` alert, and the admins are mailed. It
stays suspended until an admin names a new sponsor (which resumes it) or resumes it. Someone who
only stopped being an admin can still sign in, so they still answer for theirs.

The same outbox ends the pending approvals of the person's own tokens (and of tokens exchanged from
them) in one write (`Access::person_offboarded`): each turns `expired`, decided by `roll`, its card
saying their person can't sign in any more. A request one held is refused anyway (401, "Suspending a
grant"); the card going away means nobody is asked to approve what can't run.

### Decided (2026-12-03, the safest option each time)

- **A missed review suspends, never revokes:** a person can resume it, and nothing is lost.
- **Offboarding suspends what the person sponsors:** nothing keeps running with nobody answering for
  it.
- **A suspended grant gets 401 `suspended`, never another decision,** checked where standing is,
  before rules: a suspended credential's holder learns exactly that, and no rule can let it
  through. An approval can't either: a held request is checked again after its approval (and its
  pending approvals end with the suspension), so suspending during an incident stops what was
  already waiting on a person.
- **Reviews are off by default** (a policy setting): turning them on is the operator's choice, and
  starts no clock in the past.
- **A person's own grants need no sponsor:** they're already theirs, and offboarding already ends
  them. That includes an enterprise app's connections and a person's machine clients, which act as
  their person.
- **Resume, naming a sponsor and confirming are a person's, never a token's** (no MCP tools for
  them): what was stopped comes back only on a person's say. Suspending has a tool (`admin`), since
  stopping is the safe direction.
- **An admin's suspension is an admin's to lift,** so a person can't undo what an admin stopped.
- **`review_due` and `suspended` are kinds on `access.alert`,** the feed MCP Events already
  delivers, rather than a feed of their own.
- **Tests:** `roll-access/tests/access.rs::a_suspended_token_is_refused_at_once_and_works_again_when_resumed`
  (401 `suspended` at once, resumed it works; only an admin or the sponsor suspends; a person's own
  token takes no sponsor), `a_missed_access_review_suspends_the_token_with_an_alert`,
  `a_sponsors_offboarding_suspends_what_they_sponsor`,
  `a_held_request_is_refused_once_its_token_is_suspended_or_revoked` (a request held for an
  approval, its token suspended or revoked meanwhile, approved after: refused, the approval ended),
  `a_held_request_is_decided_again_after_its_wait` (its person disabled, a `never` added or its
  rules narrowed while it waited, approved after: refused as the gate would now; offboarding ends a
  person's tokens' approvals);
  `roll-cli/tests/token.rs::suspending_from_the_cli_stops_a_token_until_it_is_resumed`.

## Decoy tokens

A decoy (a honeytoken, as Thinkst's canary tokens are) is a token made to be found: `POST
/v1/access/tokens {…, decoy: true}` (the builder's "A decoy"). Plant it where only an intruder would
look (an old repo, a wiki page, a backup's config):

- It never allows anything, whatever its rules say, and never waits for an admin's approval.
- Any use answers exactly as a revoked or made-up token does (401 `invalid_token`), so whoever
  holds it learns nothing, and the gate checks it before anything else (the idle-token rule would
  otherwise retire a token nobody uses). The refusal goes out first: what follows is recorded on
  a blocking thread after it (`spawn_blocking`, the gate's and the token exchange's), so its
  timing is an unknown token's, never a decoy's.
- Each use is written on the token (`last_used_at`, `last_used_ip`), to the audit log
  (`source: "decoy"`, the route and the client), mailed to its owner and every admin (once an
  hour per decoy and person across nodes: each mail is claimed through the store), and kept on the operator's alert feed (`GET /v1/access/alerts`, MCP
  Events' `access.alert`, `decoy_used`, once an hour per decoy across nodes). A decoy can't be
  turned into a working token.
- It's checksummed like any `rlt_`, so scanners report a leaked decoy too. `Access::revoke_leaked`
  leaves it armed: it allows nothing, and being found is what it's for. Where it was seen goes in
  the audit log (`source: "leak"`, `decision: "decoy"`); its use, wherever it was found, still
  alerts as above. Revoking it by hand ends the trap (roll secrets' decoy key ends too).
- roll secrets plants them as decoy keys (docs/secrets.md, "Decoys"). rolld mints each with
  `Access::mint_decoy`, owned by whoever planted it, and revokes it with `Access::revoke_decoy`
  when its key changes or goes. A product hears each use through `Access::on_decoy`, after the
  audit row and the mail. A decoy is never a live grant for a product's background work or for
  reach (`Grants::grant` answers `None`).

## Leaked tokens

Other products' secrets made the same way are found and revoked the same way: apps' deploy hooks
(`rlk_`, the secret in a hook's URL), previews' deploy hooks (`rlb_`) and bypass secrets (`rpb_`), SSO connections' SCIM tokens (`rlp_`, docs/accounts.md)
and roll secrets' request links' answer tokens (`rlq_`, cancelling the request; docs/secrets.md)
are in `SECRET_PREFIXES`, and a product registers how to revoke its own with `Access::on_leaked`
(rolld wires apps' when apps is in, previews' when they are, and accounts' and secrets' always). The audit log has each revocation.


A token pasted into a file is a token anyone who reads that file holds. roll revokes one as soon as
it's found, as GitHub does for its own tokens:

- **In roll code.** Everything that lands, in any repository, is read after it lands. The scanner
  reads the store's durable land log, never inside the lander, with a cursor of its own and one
  node at a time (`code-control/src/leaks.rs`). It reads every changeset a landing added (up to
  50), and the changed files up to 1 MiB each, at most 500 files and 64 MiB a landing; a file it
  can't read is skipped, never retried forever. A file that mentions a token prefix goes to
  roll-access, which matches checksums and revokes each live token. A token found in a private
  repository says only that and the repository's id (whoever owns the token may not read it).
- **Pushed to a connected repository.** A push to a repository connected through roll code's
  GitHub App (or another git host's connection) doesn't land, so the land log never has it: it's
  read after it's in roll, in roll code's delivery queue, as roll secrets' push check reads it
  (docs/secrets.md, "On GitHub.com: roll code's GitHub App", its bounds too), whether or not a roll
  secrets project stands for the repository. On a project's repository roll secrets' scan revokes
  the tokens it finds; on any other, the lines that mention a token prefix go to roll-access the
  same way, with no check run. Named as above: a private repository by its id only.
- **From GitHub.** `POST /v1/access/leaks/github` takes reports from GitHub's secret scanning
  partner program: tokens found in public repositories, gists and issues. Each report is signed
  with one of GitHub's ECDSA P-256 keys (`Github-Public-Key-Identifier` and
  `Github-Public-Key-Signature`, checked against
  `api.github.com/meta/public_keys/secret_scanning`: cached for an hour, fetched again at most once
  a minute and one fetch at a time, and a failed fetch leaves the keys there were). roll revokes the live tokens and answers each with its
  `token_hash` and `true_positive` or `false_positive`. An unsigned or wrongly signed report
  changes nothing.
- **From roll secrets.** Text roll secrets sees leave goes to `Access::revoke_leaked` too (rolld's
  `Workloads::revoke_leaked`, docs/secrets.md "When a value leaks"): a report of published text
  (`POST /v1/secrets/projects/{id}/leaks` with `leaked: true`), a push let through a pre-receive
  hook with break glass, and every push roll code's GitHub App reads, private repositories too.
  A plain scan or a refused push is text that hasn't left, and revokes nothing.
- A decoy is never revoked as a leak ("Decoy tokens").
- A revoked token answers 401 on its next request. The grant keeps `revoked_why` ("found in
  acme/site .env at 1a2b…", shown in the dashboard), and the audit log gets a row (`source:
  "leak"`, `decision: "revoke"`).

## Rate limits

A grant may have `rate_per_minute` (the builder's "Requests a minute", `roll token create --rate`,
the consent screen), like Stripe's and GitHub's per-key limits. It protects roll from a runaway
agent loop; it isn't billing.

- A GCRA per grant (`roll-access/src/rate.rs`): a full minute's worth may come at once, then one
  request every `60 s / rate`. Counted in memory on each node, with no shared write per request:
  each of N serving nodes enforces its share, the rate over N rounded up (`Access::rate_share`, N
  from the cluster's live nodes), so the fleet allows about the rate. A client whose requests all
  reach one node gets that node's share. The `RateLimit-*` headers give the share this node enforces.
- Every MCP tool call counts, as the route it calls; the `/v1/mcp` envelope doesn't, so a batch of
  calls (at most 100 messages) counts each call. A hop to an owner counts where it was decided.
- Allowed answers carry `RateLimit-Limit`, `RateLimit-Remaining` and `RateLimit-Reset` (seconds).
  Over the limit the answer is `429` `{code: "rate_limited", retry_after, limit}` with
  `Retry-After`, before anything is looked up or written: no audit row, no `last_used_at`, so a
  flood stays cheap. Over MCP the `/v1/mcp` request itself answers that `429` (the MCP SDKs raise it
  with its body, so the agent sees when to retry).
- A rule's daily quota ("Quotas") is a count a day, shared by every node, and past it the request
  asks a person rather than being refused.
- An MCP upstream has limits of its own, set by the operator and counted the same way, by the
  same limiter ([mcp.md](mcp.md#limits-and-health)): past one, the call's route answers `429`
  `upstream_rate_limited` with that limit in `RateLimit-*` (the grant's allowance isn't written
  over it), and over MCP it's a tool error, since the connection itself isn't over anything.

### Caps per person

A rate limit and a quota are per grant, so a person with 20 tokens has 20 times the allowance (gap
review 9). Two policy settings bound the sum, like GitHub's and Atlassian's caps on a person's
tokens. Both are off by default. Decided 2026-12-06 (safest; kept):

- **`max_rate_per_minute`** (1 to 100,000): a grant made or changed from then on has a
  `rate_per_minute` at or below it. A token, or a machine client, asked for without one or with
  more is refused with a `400` naming the cap: `POST /v1/access/tokens`, a change to a token's
  rules, lifetime, addresses or rate, a rotation and an approval remembered for good. Nobody picks a
  rate on some paths. There the grant gets the cap instead of a refusal
  (`Access::within_rate`): a consent's or a device's connection, a step-up (it only lowers the
  rate), an enterprise app's connection, an exchanged child and a product's own token
  (`Access::create_grant`). The consent screen's own rate field still applies when it's lower. It
  is one check with `max_days`, `Access::meets_policy`.
- **`max_tokens_per_person`** (1 to 100): the most live tokens and connections one person holds,
  counted as roll's own cap of 100 counts them. That is every grant of theirs that isn't revoked,
  an exchanged child only until it ends, and no workloads. The store counts in the write that makes
  the grant, with the policy read in the same transaction (`store::check_room`). Past it, the
  request is refused with `409` `conflict`: "roll's policy: a person holds at most <n> live tokens
  and connections, and you have <m>: revoke ones you don't use first". Left out, roll's own
  100 applies.
- **What a person can add up to** is then at most `max_tokens_per_person` × `max_rate_per_minute`
  requests a minute. A rule's daily quota stays per grant ("Quotas"), so the count also bounds the
  quotas added up.
- **Nothing made before breaks.** Both hold grants made or changed after them, as `max_days` does.
  A running agent's token keeps its rate, and someone past the count keeps every token they hold.
  The checkup names them instead ("Checkup", `over_cap`): each grant over the rate cap, and for each
  person over the count, as many of their least recently used tokens as they're over by.
- Workload logins (minutes long, capped by count per identity) and decoys (they allow nothing) aren't
  asked for a rate.

## Listing tokens

`GET /v1/access/tokens` answers a page at a time, filtered and ordered in the database (Okta's and
Entra's lists do the same): no request reads every grant, and the Connections page asks only for the
page it shows. Decided 2026-12-06 (safest; an unbounded answer was the bug, so it's a breaking
change and roll's own clients changed with it):

- **The page.** `{tokens, next}`, newest first (`created_at`, then `id`). `limit` is 500 when
  absent, 1 to 1,000 when given (`400` otherwise). `next` is an opaque cursor (the last row's
  `created_at` and `id`), `null` on the last page; `after=<next>` asks for the page after it, and a
  cursor the list didn't give is a `400`. Rows made while paging never repeat or shift a row.
- **Filters**, all in the query and all combined: `q` (a substring of the name, id or hint, any
  case), `user` (`usr_…`: that person's), `status` (`live`, `suspended`, `revoked` or `expired`,
  several joined by commas; `live` works now, `suspended` is stopped until resumed, a revoked one
  is `revoked` even past its expiry), `hint` (exactly that hint, `rlt_…a1b2`: a pasted token's,
  worked out by the caller; a `hint` or `q` holding a secret is a `400`), `product` and `resource`
  (as before), `kind=workload` and `org` (the tokens inside an org, its owners' and admins' view:
  "Org admins"). A person sees their own and those they sponsor, whatever they ask, and with `org`
  the org's.
  A filter on `product` can leave a page short of `limit` while `next` is set: a rule the database
  narrowed to is checked against the rules themselves.
- **Activity** is each row's last 24 hours (this hour and the 23 before) `{allowed, denied,
  asked}`, from per-hour counters (`grant_activity`) the audit writer adds to in the same write as
  the grants' usage counts, never a scan of the audit log per request. Only a token's own requests
  count (`source` `api` or `mcp`), as before. An upgrade fills the last day from the audit log once.
- **Roll's own clients.** The Connections page searches and pages on the server and polls only the page
  it shows, and People's view of one person (`user`) asks for their working ones a page at a time;
  `roll token list` takes `--search`, `--user`, `--status`, `--hint`, `--limit`,
  `--after` and `--all` (every page); `access_list_tokens` takes the same fields; roll secrets'
  project tokens page through theirs.
- **Other readers.** `GET /v1/access/clients` reads one row per connected client, not every grant;
  a person's export reads only theirs (`grants_user`); roll's own sweeps (the checkup, expiry
  reminders, roll secrets' report of tokens outliving its guardrail) still read every grant they
  decide about, and say so where they do.

## Storage

On a single node the data is SQLite at `<home>/access.db`; with the system database
(`ROLL_SYSTEM_DATABASE`) it's that database's `access` schema, shared by every node without
leases (each read-then-write is one `code_sql` write).

```sql
grants(id PRIMARY KEY, name, kind, rules JSON, expires_at, not_before, ip_allow JSON, created_by, created_at,
       last_used_at, last_used_ip, revoked_at, client_id)
secrets(hash PRIMARY KEY, grant_id, kind /* token | access | refresh */, expires_at, created_at)
approvals(id PRIMARY KEY, grant_id, …, request_hash, state, created_at, decided_at, decided_by, expires_at)
audit(id PRIMARY KEY, at, grant_id, …)
oauth_clients(id PRIMARY KEY, name, redirect_uris JSON, uri, created_at, last_used_at)
oauth_codes(hash PRIMARY KEY, client_id, grant JSON, redirect_uri, challenge, resource, expires_at)
quota_use(grant_id, rule /* the rule's key */, action, day /* UTC, days since 1970 */, n, PRIMARY KEY (grant_id, rule, action, day))
grant_activity(grant_id, hour /* hours since 1970 */, allowed, denied, asked, PRIMARY KEY (grant_id, hour))
```

## One CLI home

`roll access` is where the CLI reads and changes access. Decided 2026-12-05 (safest: nothing
renamed or removed):

| Command | Old name, still working | Route |
| --- | --- | --- |
| `roll access who-can <product> <resource> <action>` | `roll token who-can` | `GET /v1/access/reach` ([Who can do X](#who-can-do-x)) |
| `roll access simulate` | (none) | `POST /v1/access/simulate` ([What would change](#what-would-change)) |
| `roll access audit [verify\|digests]` | `roll mcp audit` | `GET /v1/access/audit…` ([Audit](#audit), [Tamper evidence](#tamper-evidence)) |
| `roll access sinks [add\|retry\|skip\|rm]` | `roll mcp sinks` | `/v1/access/audit/sinks` ([Audit sinks](#audit-sinks)) |
| `roll access policy` | `roll token policy` | `GET`/`PUT /v1/access/policy` ([Managing grants](#managing-grants)) |
| `roll access request`, `elevations`, `end` | (none) | elevations ([Time-boxed elevation for people](#time-boxed-elevation-for-people)) |

- **The old names stay** as hidden aliases: the same flags, the same answers, the same routes; only
  help lists the new ones. Scripts and docs written with the old names keep working.
- **Nothing else moved.** Tokens stay `roll token …` (create, list, edit, tighten, narrow, test,
  clients, enterprise); clients, approvals and the gateway stay `roll mcp …` (config, install,
  approvals, approve, notify, upstream). `roll mcp policy export` is a client's managed settings,
  not roll's policy, so it stays.
- `roll-cli/tests/token.rs::roll_access_answers_as_the_old_names_do` holds both spellings to one
  answer.

## HTTP API

Under `/v1/access`. Bodies are JSON; errors are `{"error": string, "code"?: string}`.

| route | who | what |
| --- | --- | --- |
| `GET /v1/access` | any grant | the caller: the operator, or its own grant (rules, expiry) |
| `GET /v1/access/catalog` | any grant | products, actions, presets, every classified route, and `lifetime_caps` (`[{product, days, why}]`: products whose own policy caps the grants that reach them) |
| `POST /v1/access/check` | any grant | `{method, path, body?, headers?, token?, rules?, ask_otherwise?, agent?, at?}` → `{decision, product, action, resource, route, rule, why?, code?, guardrail?, unusual?, also?}` (`also: [{product, action, resource, outcome, why?}]`: what the route also writes as the caller in another product, as that product decides it inside the request, `allow` or `deny`, never part of `decision`; apps' deploys and redeploys writing roll secrets, "A deploy writes roll secrets as its caller"; a guardrail's refusal: `code: policy_never`, `guardrail: {index, text, entry, unmet?}`; a call of an upstream's tool is checked against its argument constraints from `body.arguments`, and one that missed a rule's set names it in `rule` (`kind: "unmet"`) and `why`, never the value; `agent`: decided as an MCP call; `at`: rules' time windows decided for that RFC 3339 time, "Time windows", and quotas counted for its day, "Quotas", answered as `quota: {action, quota, used, resets_at}`): what the evaluator would decide, without running it, and the rule that would allow or ask (`rule`, "Which rule decided"; `null` for a denial, but for the constraint sets a call missed). A grant checks itself; the operator names `token`; with `rules` (and `ask_otherwise`), the decision a token made with them would get, never stored: the operator's any rules, a person's as their own token would be, a grant's only rules it covers (403 otherwise). `token` with `rules` is a 400 ("Testing access as code") |
| `GET /v1/access/tokens` | access read | `{tokens, next}`: a page of grants, newest first (no secrets), each with `activity`: its last 24 hours' requests `{allowed, denied, asked}`; `?limit=` (500 when absent, at most 1,000), `&after=` (the previous page's `next`), `&q=` (name, id or hint), `&user=`, `&status=` (`live`, `suspended`, `revoked`, `expired`, comma-joined), `&hint=` (a token's hint, never the token), `&product=` (and `&resource=`) only those with a rule on that product by name (naming that `{id}` or `{project}`), as a product's page lists its own tokens; `&kind=workload` the workload tokens instead ("Listing tokens") |
| `POST /v1/access/tokens` | access admin | `{name, rules, expires_at?, ip_allow?, rate_per_minute?, decoy?}` → 201 `{grant, token}`; `token` is shown this once; `decoy`: a honeytoken ("Decoy tokens"); 403 `reauth_required` from a session without a recent proof |
| `GET /v1/access/tokens/{id}` | access read | a grant, and `quota_use: {today: [{rule, action, quota, used}], resets_at}` when its rules have quotas ("Quotas"); a held OAuth connection's `client_changed: {fields, was, now}` ("When a client changes") |
| `PATCH /v1/access/tokens/{id}` | access admin | `{name?, rules?, expires_at?, ip_allow?, rate_per_minute?}`: narrow or widen (within the caller's own); `rate_per_minute: null` takes the limit off |
| `DELETE /v1/access/tokens/{id}` | access admin | revoke, at once |
| `POST /v1/access/tokens/{id}/suspend` | access admin: an admin, its owner or sponsor, or a token covering it | `{note?}`: refused with 401 `suspended` from its next request, everything kept; 409 if it already is → the grant ("Suspending a grant") |
| `POST /v1/access/tokens/{id}/resume` | access admin: an admin, or its owner or sponsor for a person's suspension (its sponsor for a missed review); never a token | it works again → the grant; 409 if it isn't suspended |
| `PUT /v1/access/tokens/{id}/sponsor` | access admin: an admin only | `{sponsor: "usr_…"}`, a person who can sign in → the grant; 409 for a person's own; resumes one suspended for its sponsor's offboarding ("Sponsors") |
| `POST /v1/access/tokens/{id}/confirm` | access admin: its sponsor or an admin; never a token | its access review: the clock starts again, and a missed review's suspension ends → the grant ("Access reviews") |
| `POST /v1/access/tokens/revoke` | operator | `{ids, why}`: every listed token revoked at once, all or none (404 for an unknown id), `why` on each → `{revoked: Grant[]}` |
| `POST /v1/access/people/{user}/revoke` | operator | `{why, sessions?: true}`: cut a person off ("Cutting a person off") → `{user, ended: {tokens, connections, machine_clients, approvals, sessions?, upstream_sign_ins?, code_tokens?, machine_links?, chat_links?, ssh_keys?, apps_sessions?}, revoked: Grant[]}`; idempotent; 502 `incomplete` when a hook failed (call again) |
| `POST /v1/access/requests` | the token itself | `{product, action, resource?, environment?, path?, index?, for, reason}`: ask for one more rule for a while ("Access requests"); `202` the pending approval |
| `DELETE /v1/access/tokens/{id}/temporary/{approval}` | operator | take back what an approval allowed it for a while, and the approval if its request hasn't used it |
| `POST /v1/access/simulate` | access admin | `{token, rules}`, `{policy: {never?, agents_ask?, flow_guard?, unusual?}, replace?}` (lists added to the policy's unless `replace`) or `{upstream: {id, tool, action?, constraints?}}`, with `days?` (1-90, 7) and `max?` (1-20,000, 5,000) → `{days, since, rows: [{audit_id, at, grant, user?, route, product, resource, action, was, would_be, rule_was, rule_would_be}], totals: {replayed, changed, gained, lost, may, skipped}, capped, lists?}`: the last days' requests replayed against a proposed change; read-only, no values ("What would change") |
| `POST /v1/access/tokens/{id}/tighten` | operator | `{from, days?}`: apply the proposal, made again now, if its rules are still `from` (else 409) → the grant |
| `GET /v1/access/checkup` | access read | the live tokens that need attention: `{computed_at, tokens: [{grant, findings: [{kind, why, fix}]}], reseal?, policy?}`, `computed_at` the oldest check behind the stored `narrower` findings (`null` when none of the caller's tokens has been checked yet) ("Stored findings"); `reseal` (`{key, resealed: "all" \| n, unopened, finished_at}` or `null`) only to whoever sees every token ("Key rotation"), and so `policy` (`[{list: "never" \| "agents_ask" \| "approval_rules", index, why}]`: the policy's entries that match nothing, or a guardrail that holds more than it says) |
| `GET /v1/access/reach` | access admin (a person: their own lines, and their project's when they're an admin of it) | `?product=&resource=&action=&index=&environment=&limit=&after=&at=` → `{product, resource, action, lines: [{kind, id, name, user?, handle?, outcome, rule?, role?, ask_otherwise?, private?, expires_at?, last_used_at?}], total, next, seen, outside?, people?, never?, agents_never?}`: every principal that can ("Who can do X") |
| `GET /v1/access/tokens/{id}/networks` | access read | the networks it's been used from: `[{network, first_at, last_at}]`, newest first ("New networks") |
| `GET /v1/access/tokens/{id}/tools` | access read | what an agent connected with it is offered over MCP: `{tools: [{name, title, product, read_only, destructive}], prompts, context_tokens}` (served by roll-mcp, which reads the token as the caller first); the token page shows it |
| `GET /v1/access/tokens/{id}/tighten` | access read | `?days=` (1-90, 30): `{since, days, used: [{product, action, resource, count, last_at}], rules, narrower}`: its rules narrowed to what it used ("Tighten to what it used") |
| `POST /v1/access/tokens/{id}/rotate` | access admin | `{keep_old_for_s?}`: a new secret with the same rules; the old one stops at once, or works that long (at most 604800, a week: Stripe's roll key), and what it holds open ends with it, within about a minute; in its grace the old one calls products but manages no tokens (403 `rotated_secret` on `/v1/access`) → `{grant, token}`; not for OAuth connections |
| `GET /v1/access/approvals` | access read | newest first; `?state=` one of pending, approved, denied, expired, used (another is a 400), `?grant=<id>` (one token's), `?limit=` (at most 500) |
| `GET /v1/access/approvals/{id}` | the grant that asked, or access read | an approval; `?wait=55` waits for a decision |
| `GET /v1/access/approvals/decided` | any grant (its own), a person (their tokens'), the operator (all) | `{events, next}`: approvals decided after `?after=` (each decision's `seq`, given in the deciding write, so none is missed), oldest first, `?limit=` (at most 500); `?latest=1` answers only the newest place (not with `after`). Each says its `id`, `state`, `product`, `action`, `resource`, `tool`, `summary`, `decided_by` and `reason`, never the request's arguments. MCP Events' `access.approval` reads it |
| `POST /v1/access/approvals/{id}/approve` | operator | `{remember?: "1h" \| "8h" \| "1d" \| "7d" \| "30d" \| "always"}`: also allow the same action on the same resource ("Remembered approvals") |
| `POST /v1/access/approvals/{id}/deny` | operator | `{reason?}` |
| `GET /v1/access/audit` | access read | `?grant=&user=&connection=&product=&action=&decision=&source=&resource=&before=&since=&after=&limit=`; `since` is rows at or after a time and `before` rows before one (unix ms; `before` also pages: the oldest row's `at`); `after` answers the chain from after that `seq` on, in its order, from where the log starts, up to 10,000 rows (`limit`), rows without a place left out; a `jsonl` export's rows carry `seq`, `hash` and a digest row's `digest` ("Tamper evidence"); `user` is who did it (a person's `usr_…`: their sessions' requests and their own tokens'); `connection` is one MCP connection's rows (`conn_…`, "Audit"); `resource` is who touched it: that resource or anything under it (`cl_1` finds `cl_1/logs-a`); `&format=jsonl` answers one event per line and `&format=csv` a row each (UTC times, every cell quoted; a formula character is defused with `'` at a cell's start and after a `;`, tab or `|` inside it, which some spreadsheets split on), as a download (the audit page and `roll access audit --format csv` or `jsonl`). Rows that name people (`usr_` ids: an account event's actor, a change's `by`, a resource) carry `actor_handle` and `resource_handle`, disabled and deleted people too, looked up for each answer; the CSV has them, then `user`, then `connection`, as its last columns |
| `POST /v1/access/leaks/github` | public (GitHub's signature) | GitHub secret scanning reports: `[{token, type, url, source}]` → `[{token_hash, token_type, label}]`; live tokens are revoked |
| `GET /v1/access/audit/digests` | access read (a person who isn't an admin: 404) | `?limit=` (default 100): `{chain, chained, head, jwks, digests}`, what `roll access audit verify` checks with ("Tamper evidence") |
| `GET /v1/access/audit/sinks` | operator | where the log streams: `Sink[]` (`{id, kind, url, headers, status, error, last_partial_at, last_partial_rejected, cursor_at, delivered_at, created_at, created_by}`; `kind` `webhook` or `otlp`, `headers` an `otlp` sink's header names, `status` `new`, `ok`, `partial` or `error`) |
| `POST /v1/access/audit/sinks` | operator | `{url, from_start?, kind?, headers?}` → 201 `{sink, secret}`; a webhook's secret is shown this once (`null` for `otlp`) |
| `POST /v1/access/audit/sinks/{id}/retry` | operator | a failed sink's batch at the next sweep → 204 |
| `POST /v1/access/audit/sinks/{id}/skip` | operator | move a failed sink past the batch it holds → `{skipped}` (409 when it holds none); audited |
| `DELETE /v1/access/audit/sinks/{id}` | operator | stop streaming → 204 |
| `GET /v1/access/enterprise` | operator | `{idps, apps}`: the trusted identity providers and apps (never a secret) |
| `PUT /v1/access/enterprise/idps` | operator | `{idps: [{issuer, jwks?, matching?, name?}]}` |
| `POST /v1/access/enterprise/apps` | operator | `{name, rules, public_jwk?}`: 201 `{client_id, client_secret?}` (the secret once) |
| `PATCH /v1/access/enterprise/apps/{id}` | operator | `{name?, rules?}`: the app as changed; its people's connections take new rules in the same write |
| `POST /v1/access/enterprise/apps/{id}/rotate` | operator | `{public_jwk?, keep_old_for_s?}`: a new key, or a new `client_secret` answered once; the old secret works that long (at most a week) or stops now with every token its people hold, and what those hold open ends within about a minute |
| `DELETE /v1/access/enterprise/apps/{id}` | operator | remove an app, revoking its people's connections: `{revoked}` |
| `GET /v1/access/policy` | operator | `{max_days, require_expiry, max_idle_days, max_rate_per_minute, max_tokens_per_person, approve_people, approval_rules, agents_ask, mcp_lockdown, mcp_read_only, mcp_require_grant, oauth_clients, approval_wait_minutes, never, exempt_admins, flow_guard, flow_guard_acts, unusual, reviews}`: roll's rules for every grant, what needs several approvers ("Two-person approvals"), and what nobody may do ("Guardrails") |
| `PUT /v1/access/policy` | operator | change them; a grant made, rotated, or whose rules, lifetime or addresses change, must fit (consent too). Removing or changing a guardrail, or `exempt_admins`, is the operator's own token's only (403 for an admin signed in) |
| `GET /v1/access/notify` | operator | where approvals are posted: `{chat: {install, channel, approvers} \| null}` |
| `PUT /v1/access/notify` | operator | `{chat: {install, channel, approvers} \| null}` |
| `GET /v1/access/oauth/clients` | access read | MCP clients with a live connection |
| `GET`, `PUT /v1/access/oauth/register/{client_id}` | public (the client's `registration_access_token`) | RFC 7592: read or update a registered client's registration (`PUT` takes all of it, as registration does; its id stays). A client nobody has consented to yet registers again instead (400). A change holds its connections ("When a client changes"); 401 for a wrong token or another client's |
| `GET /v1/access/oauth/clients/{id}` | access read | a client: registered, or known by its metadata document or its site's address (docs/mcp.md, "Connect your site"), with `first_party`, `site` and, when it has one, `logo` (a `data:` URL); only the operator's and signed-in people's lookups fetch anything, a token's never |
| `POST /v1/access/oauth/authorize` | operator | the consent screen's answer: `{client_id, redirect_uri, code_challenge, state, resource, name, rules, expires_at?}` → `{redirect}` |
| `POST /v1/access/oauth/device_authorization` | public | RFC 8628: `client_id`, `scope` (form) → `{device_code, user_code, verification_uri, verification_uri_complete, expires_in, interval}`; 10 a minute per network |
| `GET /v1/access/oauth/devices/{code}` | operator or person | the device request a code names (any case, dash optional): `{user_code, client, scope, network, created_at, expires_at}`; 404 for a wrong one, 429 after ten wrong in a minute |
| `POST /v1/access/oauth/devices/{code}` | operator or person | allow it what the body says (`{name?, rules, expires_at?, ip_allow?, rate_per_minute?, ask_otherwise?}`, as the consent screen) → `{grant_id, pending}` |
| `DELETE /v1/access/oauth/devices/{code}` | operator or person | refuse it: its next poll answers `access_denied` |

OAuth's public endpoints (discovery, registration, token, revocation) are in [mcp.md](mcp.md#authorization).

The MCP gateway's routes are product `mcp` (its resources are upstream MCP servers, `mcpu_…`;
[mcp.md](mcp.md#gateway) has their bodies and answers):

| route | who | what |
| --- | --- | --- |
| `GET /v1/mcp/upstreams` | mcp read; a signed-in person | the upstreams the caller's rules reach (never a credential); a person who isn't an admin sees the ones that take their own sign-in |
| `POST /v1/mcp/upstreams` | mcp admin | register one; its credential is the operator's alone to set, and so is one that takes people's own sign-in |
| `GET /v1/mcp/upstreams/{id}` | mcp read | one, with its pinned tools and which are held; with mcp admin on it, `stats` too (how its calls went lately) |
| `POST /v1/mcp/upstreams/{id}/review` | mcp admin | pin what it lists now |
| `PATCH /v1/mcp/upstreams/{id}` | mcp admin | its limits: how many calls of its tools roll lets through a minute, in all and for each caller ([mcp.md](mcp.md#limits-and-health)) |
| `DELETE /v1/mcp/upstreams/{id}` | mcp admin | remove it |
| `POST /v1/mcp/upstreams/{id}/tools/{tool}/call` | mcp read, write or delete; a signed-in person on an upstream that takes their sign-in | one call of a pinned tool, as the action it was pinned with, or the stricter one the operator holds it at |
| `POST /v1/mcp/upstreams/{id}/prompts/{prompt}/get`, `…/prompts/{prompt}/complete` | mcp read (on the upstream, or `{prompt}` by name in `index`); a signed-in person as for a call | one pinned prompt filled in by the upstream, or what it suggests for an argument ([mcp.md](mcp.md#prompts-and-resources)) |
| `POST /v1/mcp/upstreams/{id}/resources/{resource}/read` | mcp read (on the upstream, or `{resource}` by name in `index`); a signed-in person as for a call | one pinned resource, at its own URI or one its pinned template stands for |
| `PUT /v1/mcp/upstreams/{id}/prompts/{prompt}/curation`, `…/resources/{resource}/curation` | mcp admin | how one pinned prompt or resource is offered: another name, or hidden |
| `PUT /v1/mcp/upstreams/{id}/tools/{tool}/curation` | mcp admin | how one pinned tool is offered: another name, the operator's own description, hidden, or a stricter action than its annotations gave it, never a looser one ([mcp.md](mcp.md#curating)); the pin doesn't move |
| `GET /v1/mcp/upstreams/{id}/connections` | mcp admin | who signed in to an upstream with their own account (never a token) |
| `DELETE /v1/mcp/upstreams/{id}/connections/{user}` | mcp admin | drop one person's connection |
| `PUT`, `DELETE /v1/mcp/upstreams/{id}/hook` | mcp admin, and only the operator or a project admin in their own session (403 for a token) | its [hook](mcp.md#hooks): `{url}` → `{upstream, hook, secret}`, the secret answered this once; `DELETE` takes it off |
| `PUT`, `DELETE /v1/mcp/upstreams/{id}/recording` | mcp admin, as for its hook | record its calls (`{retention_days?}`), or record nothing more ([mcp.md](mcp.md#recording-an-upstreams-calls)) |
| `GET /v1/mcp/upstreams/{id}/recordings` | mcp read | the records that haven't expired, newest first, never their content: all of them for whoever manages the upstream or may reveal on it, else the caller's own |
| `GET /v1/mcp/upstreams/{id}/recordings/{rec}` | mcp reveal | one record with its content |
| `GET /v1/mcp/registry/{api}/servers`, `…/servers/{name}/versions`, `…/versions/{version}` | mcp read (each entry kept to the upstreams the caller's rules reach) | the upstreams as a private MCP Registry, `{api}` `v0.1` or `v0` ([mcp.md](mcp.md#private-registry)) |
| `POST /v1/mcp/upstreams/{id}/connect`, its `/callback`, `DELETE /v1/mcp/upstreams/{id}/connection` | a person, in their session | sign in to an upstream with their own account, and end it: never a token (no row; the gate refuses one) |

`mcp` is a product a person's own token can name (`USER_REACH`), for the upstreams that take
their own sign-in: a call there goes out as the person, with their authorization at the
upstream. An upstream on the operator's shared credential is never a person's: the route refuses
their token whatever its rules say.

## Classification

Every route rolld serves is in the catalogue, or deliberately left to its own credentials. At
startup rolld logs each route with its access and its classification
(`RUST_LOG=rolld::auth=debug`: `route=/v1/projects scoped=postgres access=operator`), and
`crates/rolld/tests/auth.rs` fails on any route that no grant could be classified for, outside
the list below. It also fails on a method decided only by a prefix row (`/v1/previews/{id}/`, by
method: no row of the route's own names that method; rolld logs each route's methods) that isn't
in `crates/roll-access/src/prefix-reviewed.txt` as `METHOD route`: such a route takes the prefix's
action whatever it answers (a preview's variables, with their values, were a read until they got
a row of their own), so each new one is either given its own row or looked at and listed.

A scoped token reaches a product as its operator (roll code's `Caller::Admin`), because the gate
has decided already. So a product's own admin-only check passes for whatever the catalogue lets
through. An admin-only refusal says "needs the admin token", and
`crates/roll-access/tests/admin_only.rs` finds every such message in the products' sources. It
fails unless `crates/roll-access/src/admin-only.txt` lists a request that reaches the message
and the catalogue classifies that request `admin`. Connecting a GitHub repository and landing
with `bypass` were write and deploy before this test existed.

The operator's routes (public routes, which anyone may call without a token, aren't a grant's to
classify, so the check skips them):

| routes | why |
| --- | --- |
| `/t/…`, `/v1/tasks/servers`, `/_roll/tenants` | every Tasks server but the default one, and the list of them: their own API keys and the tasks token |
| `/kafka/v3` | Confluent REST: stream API keys |
| `/git` | git smart HTTP: roll code tokens |
| `/internal/…` | signed hops between nodes |
| `/v1/code/chat`, `/v1/code/github`, `/v1/code/linear` | platforms' signed webhooks and install flows |
| `/v1/code/agents/connect`, `/v1/code/agents/login` | machines' relay link and device login |
| `/v1/code/agents/shares/{id}`, `/v1/code/names` | public pages |
| `/v1/code/review-apps` | review apps' own tokens |
| `/v1/accounts` | people's accounts (docs/accounts.md): sign-in, sessions and invites are a person's, never a token's |
| `/v1/workspace/invites` | a person's own project invites (docs/members.md): listing, accepting and declining take their session, never a token |
| `/v1/org-names` | proving that a well-known name's domain is theirs (docs/orgs.md, "Names"): a person's session, never a token |
| `/v1/org-invites` | a person's own org invites (docs/orgs.md): listing, accepting and declining take their session, never a token |
| `/v1/workspace/groups` | groups (docs/members-v1-1.md): making, changing and filling them is the operator's and roll's admins' (D12); a person's session lists the groups it's in and those with a role on a project it manages; never a token |
| `/v1/code/mcp` | roll code's MCP server calls roll code without the gate; grants use `/v1/mcp` |
| `/v1/access/elevations/{id}/confirm` | a person confirms an elevation their token asked for, in their own session; never a token |
| `/v1/access/approvals/{id}/approve` and `/deny`, `/v1/access/oauth/authorize`, `/v1/access/oauth/devices/{code}`, `/v1/access/notify`, `/v1/access/policy`, `/v1/access/audit/sinks` | the operator decides |

Rows match a route by its shape, not its parameters' names (`…/secrets/{key}/value` finds the row
written `…/secrets/{name}/value`), so renaming a parameter can never change an action. To check a
branch's routes before it merges, list them as `METHOD<TAB>PATTERN` lines and run
`cargo run -p roll-access --example classify < routes.txt`: each line comes back with its product,
action and row, `NONE` for a route no grant could call, and `MISSING PARAMS` when a row's resource
or environment parameter isn't in the route.

The rest of the work list is in [mcp-next.md](mcp-next.md).
