# Accounts and sign-in

roll's own accounts: people sign in to roll.sh with Google, GitHub or a link sent by email (the
same mail carries a one-time code), with an authenticator app (TOTP) as a second factor. Nobody
signs up unless an admin added their address, or their address's domain is open to join
([Who can sign in](#who-can-sign-in)). There are no passwords.

- Code: `crates/roll-accounts` (store, flows, mail, OAuth, the `/v1/accounts` router), mounted by
  `crates/rolld/src/accounts.rs`. The session check is part of rolld's one gate,
  `crates/roll-auth` (`SignedIn`, CSRF), so every product sees a signed-in user the same way.
- Tests: `crates/roll-accounts/tests/flows.rs` (the router behind the real gate, on SQLite and,
  in `pnpm test:code --docker`, again on Postgres, with fake GitHub and Google servers and the file
  outbox) and `crates/rolld/tests/auth.rs` (every
  operator route refuses a non-admin session with 403).
- Phase 1 is the backend and this contract. The dashboard's sign-in screen and account settings
  are built against it.
- Orgs (docs/orgs.md): anyone signed in makes one. An org's name shares one namespace with
  people's handles and roll code's owners, and a person's own handle is their personal namespace
  (`Namespace::Person`, where billing will attach).

Why a crate of its own: accounts need a database, HTTP clients, SES and crypto. `roll-auth` is the
gate every product links, so it stays free of all that and only defines what a session looks like
on a request (`roll_auth::SignedIn`) and the trait rolld's gate calls to resolve one
(`roll_auth::Sessions`). roll code can be off on a node, so accounts can't live in `code-control`.

## Where it runs

Accounts are always on, like workspace projects: not a product in `ROLL_PRODUCTS`.

- On a single node, the data is SQLite at `<home>/accounts.db`.
- With the system database (`ROLL_SYSTEM_DATABASE`), the data is Postgres, schema `accounts`.
  Every node serves every route. Nothing that matters is kept on a node: sessions, OAuth states,
  codes and failure counts are rows, and every read-then-write is one `code_sql` write.

## Tables

Times are unix milliseconds. Ids are a prefix and 14 random characters of `[0-9a-z]`.

```sql
users(id TEXT PRIMARY KEY,               -- usr_…
      email TEXT NOT NULL UNIQUE,        -- lowercased, verified
      handle TEXT NOT NULL UNIQUE,       -- the roll code owner's name
      name TEXT NOT NULL,
      admin INTEGER NOT NULL,            -- 1: acts as the operator
      disabled INTEGER NOT NULL,
      code_owner_id TEXT,                -- own_…, set once the owner exists
      invited_by TEXT NOT NULL,          -- 'operator' or a usr_ id
      created_at INTEGER NOT NULL)
identities(provider TEXT, subject TEXT,  -- 'github' | 'google', the provider's stable user id
           user_id TEXT NOT NULL, email TEXT NOT NULL, login TEXT NOT NULL,
           created_at INTEGER NOT NULL, PRIMARY KEY (provider, subject))
invites(id TEXT PRIMARY KEY,             -- inv_…
        token_hash TEXT NOT NULL UNIQUE, -- sha256 of the token
        email TEXT NOT NULL, admin INTEGER NOT NULL, handle TEXT,
        created_by TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
        used_at INTEGER, used_by TEXT,
        claim_owner_id TEXT)             -- the roll code owner its account holds ("Claiming an owner")
sessions(token_hash TEXT PRIMARY KEY,    -- sha256 of the cookie's token
         id TEXT NOT NULL UNIQUE,        -- ses_…, what the API shows
         user_id TEXT NOT NULL,
         level TEXT NOT NULL,            -- 'full' | 'mfa' (second factor still owed)
         created_at INTEGER NOT NULL, seen_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
         user_agent TEXT NOT NULL)
email_codes(id TEXT PRIMARY KEY,         -- chl_…
            email TEXT NOT NULL, user_id TEXT, invite_id TEXT,
            code_hash TEXT NOT NULL,     -- argon2id
            attempts INTEGER NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
            link_hash TEXT,              -- sha256 of the mail's link token (none: a code alone)
            browser_hash TEXT,           -- sha256 of the asking browser's binding cookie
            return_to TEXT)              -- where the link lands
domain_policy(id INTEGER PRIMARY KEY, policy TEXT NOT NULL)  -- {domains, open, beta}: who can sign in
beta_requests(id TEXT PRIMARY KEY,       -- bta_…: who asked to join ("The beta")
              email TEXT NOT NULL UNIQUE, name TEXT, login TEXT,  -- the provider's name, GitHub login
              via TEXT NOT NULL,         -- 'email' | 'github' | 'google'
              asked_at INTEGER NOT NULL,
              state TEXT NOT NULL,       -- 'waiting' | 'approved' | 'declined'
              decided_by TEXT, decided_at INTEGER)
email_changes(id TEXT PRIMARY KEY,       -- chl_…: a move to another address, one per person
              user_id TEXT NOT NULL, email TEXT NOT NULL,  -- the new address
              code_hash TEXT NOT NULL,   -- argon2id
              attempts INTEGER NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL)
oauth_states(state_hash TEXT PRIMARY KEY, provider TEXT NOT NULL, intent TEXT NOT NULL,
             user_id TEXT, invite_id TEXT, verifier TEXT NOT NULL, nonce TEXT NOT NULL,
             browser_hash TEXT NOT NULL, return_to TEXT NOT NULL,
             created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL)
totp(user_id TEXT PRIMARY KEY, seed TEXT NOT NULL,  -- sealed with ROLL_SECRET_KEY
     enabled INTEGER NOT NULL, last_step INTEGER NOT NULL, created_at INTEGER NOT NULL)
recovery_codes(user_id TEXT, code_hash TEXT, PRIMARY KEY (user_id, code_hash))
passkeys(id TEXT PRIMARY KEY, user_id TEXT NOT NULL, credential_id TEXT NOT NULL UNIQUE,
         public_key TEXT NOT NULL,                                -- COSE, base64url
         sign_count INTEGER NOT NULL, name TEXT NOT NULL,
         created_at INTEGER NOT NULL, last_used_at INTEGER, synced INTEGER)
ssh_keys(id TEXT PRIMARY KEY, user_id TEXT NOT NULL,              -- SSH keys: roll apps' SSH
         fingerprint TEXT NOT NULL UNIQUE,                        -- SHA256:…, one account each
         public_key TEXT NOT NULL, name TEXT NOT NULL,            -- "<type> <base64>", no comment
         created_at INTEGER NOT NULL, last_used_at INTEGER,
         verified INTEGER)                                        -- added with its signature
ssh_key_challenges(nonce_sha256 TEXT PRIMARY KEY,                -- the nonce's digests, never it:
         nonce_sha512 TEXT NOT NULL, user_id TEXT NOT NULL,       -- used once, 10 minutes, one key
         fingerprint TEXT NOT NULL, expires_at INTEGER NOT NULL)
sign_in_places(user_id TEXT, place TEXT, first_at INTEGER, last_at INTEGER,  -- new-sign-in mail
         PRIMARY KEY (user_id, place))                            -- place: sha256(browser, network)
passkey_challenges(id TEXT PRIMARY KEY, user_id TEXT, purpose TEXT NOT NULL,  -- register | signin
         challenge TEXT NOT NULL, expires_at INTEGER NOT NULL)     -- used once, 5 minutes
throttle(key TEXT PRIMARY KEY, n INTEGER NOT NULL, since INTEGER NOT NULL)
account_deletions(user_id TEXT PRIMARY KEY, at INTEGER NOT NULL,     -- outboxes: other products
         claimed_at INTEGER, done INTEGER NOT NULL)                   -- act after the write
account_offboardings(user_id TEXT PRIMARY KEY, at INTEGER NOT NULL,  -- (Deleting your account,
         claimed_at INTEGER, claim TEXT, done INTEGER NOT NULL)       -- Offboarding)
account_offboarding_hooks(user_id TEXT, hook TEXT,                   -- hooks that succeeded for
         PRIMARY KEY (user_id, hook))                                -- an offboarding not yet done
```

## Secrets at rest

| secret | at rest | lifetime |
| --- | --- | --- |
| session token (`rls_` + 64 hex) | sha256 | 30 days, 7 days idle; 10 minutes while a second factor is owed |
| invite token (`rli_` + 64 hex) | sha256 | 7 days, single use |
| email code (6 digits) | argon2id (19 MiB, 2 passes), salted; PBKDF2-HMAC-SHA256 in a FIPS build | 10 minutes, single use, 5 tries |
| sign-in link token (`rll_` + 64 hex) | sha256 | 10 minutes, single use, spent with its code |
| sign-in mail's browser binding (cookie `__Host-roll_email`) | sha256 | 10 minutes |
| recovery code (16 base32, `xxxx-xxxx-xxxx-xxxx`) | sha256 | until used or replaced |
| TOTP seed (20 bytes; HMAC-SHA1, or HMAC-SHA256 when a FIPS build made it, which accepts no SHA-1 codes) | AES-256-GCM under `ROLL_SECRET_KEY`, the user id as associated data | until disabled |
| SSO client secret | AES-256-GCM under a key of its own from `ROLL_SECRET_KEY`, the connection's id as associated data | until changed or removed |
| an SSO provider's refresh and ID tokens (connections with enterprise-managed authorization on) | AES-256-GCM under a key of its own from `ROLL_SECRET_KEY`, on the session's row, the session, person and connection as associated data | the session; dropped when the toggle goes off or the connection is removed |
| OAuth state, browser nonce | sha256 | 10 minutes, single use |
| PKCE verifier, OIDC nonce | as is (useless without the state and the browser) | 10 minutes |

None of these is ever logged, `Debug`-printed or echoed in an error. Mail bodies and addresses
are logged nowhere; rolld logs only which kind of mail went out. Expired codes, OAuth states and a
user's ended sessions are deleted by the next write of the same kind, so no sweeper runs.

### Key rotation

After the deployment key is rotated (docs/secrets.md, "Key rotation": the new key as
`ROLL_SECRET_KEY`, the old one as `ROLL_SECRET_KEY_PREVIOUS`), the three sealed kinds above (TOTP
seeds, SSO client secrets, enterprise sign-ins' grants) are sealed again with the new key
(`src/reseal.rs`, on roll-keyring's sweep): every node runs a few pages of 250 a minute, each page
one write that replaces a value only while it's still the one it read, with its cursor in
`reseal_cursors`; a node that still has `ROLL_SECRET_KEY_NEXT` set reseals nothing. `GET
/v1/accounts` answers the operator and admins `reseal: {key, resealed, unopened, finished_at}`:
`resealed` is `"all"` once a pass under the current key (`key`, its id: a hash, never the key)
finished that resealed nothing and opened every value (a pass that moved anything is confirmed by
another, so at least two after a rotation), else how many it sealed again so far; `unopened` counts values no
key opens (a key dropped too soon), `null` without a deployment key. Every node also writes a
heartbeat each minute saying which key it seals with; a node on the old key (not yet restarted, or
an old blue/green node still serving) counts as live for 5 minutes after its last one, and `"all"`
needs a pass that started after every such node stopped being live (docs/secrets.md, "Key
rotation"). From `"all"` on, accounts no longer needs the previous key.

## Sessions

The dashboard is at `https://roll.sh` and the API at `https://api.roll.sh`: different origins, the
same site. A session is an httpOnly cookie that only the API's host gets:

```
Set-Cookie: __Host-roll_session=<token>; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=2592000
```

- The `__Host-` prefix means no `Domain`: another `*.roll.sh` host can't set or overwrite it.
  When the API's public URL is plain `http://` (local development), the cookie is `roll_session`
  without `Secure`. Run the dashboard and the API on the same host name then
  (`VITE_ROLL_API=http://localhost:7070` with the dashboard on `http://localhost:3000`), since
  `localhost` and `127.0.0.1` are different sites.
- The browser sends it with `fetch(url, { credentials: "include" })` (and
  `new EventSource(url, { withCredentials: true })`). CORS answers the dashboard's origins
  (`ROLL_DASHBOARD_ORIGIN`) with `Access-Control-Allow-Credentials: true`.
- Every request looks the token's hash up (one read, joined with the user). Nothing is cached:
  signing out, revoking a session, disabling a user or removing their admin flag takes effect
  on the next request. `seen_at` is written at most every 5 minutes.
- A request with an `Authorization` header is judged by that header alone; the cookie is
  ignored.
- Signing in always issues a new token. A user with a second factor first gets a session at
  level `mfa`, which only the second-factor routes below accept; passing it replaces that
  session with a new `full` one.
- A tab of the dashboard is one person's at a time (`apps/dashboard/src/lib/whose-tab.ts`). When
  they sign out, or somebody else signs in, the page is loaded anew, so nothing a page remembers
  has to be emptied by name. What pages keep in the browser's storage is put aside when somebody
  else signs in, and back when its person returns. The same person signing in again finds the tab
  as it was.

### CSRF

`SameSite=Lax` keeps the cookie off cross-site subrequests. Inside the site, and for defence in
depth, every request that carries a session cookie and isn't `GET`, `HEAD` or `OPTIONS` must
also send:

```
X-Roll-CSRF: <csrf>
```

`csrf` comes in every answer that describes the session (`GET /v1/accounts/session` and the
sign-in answers). It's derived from the session token (base64url of
`SHA-256("roll-csrf:" ‖ token)`), so it changes with every new session and needs no storage. The
header can't be sent cross-origin without a CORS preflight, which only the dashboard's origins
pass. If the request has an `Origin` header, it must be one of the dashboard's origins or the
API's own. A missing or wrong header or origin is:

```
403 {"error": "this request needs the X-Roll-CSRF header from GET /v1/accounts/session", "code": "csrf"}
```

A WebSocket upgrade is a `GET`, so the header doesn't guard it, and `SameSite=Lax` sends the
cookie from any page on the API's own site: a preview or an app served under the same domain
could otherwise open a shell, a tunnel or a forwarded port as the person. A browser always sends
`Origin` on one, so an upgrade (`Upgrade: websocket`) that rides a session cookie must come from
one of the dashboard's origins or the API's own; one with an `Authorization` header (the CLIs')
is judged by its token alone. Anything else is:

```
403 {"error": "a WebSocket with a roll session opens only from roll's dashboard", "code": "origin"}
```

The check is as good as the dashboard's origins are narrow: with `ROLL_DASHBOARD_ORIGIN` unset on a
loopback daemon (local development), any `localhost` port counts as the dashboard's, so a preview
or an app served on `localhost:<port>` passes it. Rely on it where the origins are a list.

Signing in has no session yet, so the header can't guard it. Instead, a write to `/v1/accounts`
without an `Authorization` header must send its body as `Content-Type: application/json` (else
`415`). A form on another site can post any text as its body, and the browser keeps the cookie the
answer sets. Without the rule, such a form could post the attacker's own email code and sign the
visitor in to the attacker's account. JSON from another origin needs a CORS preflight, which only
the dashboard's origins pass.

## What a session can reach (phase 1)

The gate (`roll_auth::check`) resolves the cookie, then:

| caller | roll code and agents (`/v1/code`) | projects (`/v1/workspace`) | search (`/v1/search`) | `/v1/accounts` | every other product |
| --- | --- | --- | --- | --- | --- |
| operator token | admin | all projects | all clusters | everything | everything |
| admin user | admin (the gate adds `Operator`) | all projects | all clusters | everything | everything |
| other user | their own owner (`Caller::Owner`, token name `session`) | the projects they're members of, as their role allows (docs/members.md); roll secrets, roll previews, Postgres, Redis and roll apps too | their own clusters, and their projects' | their own account | `403` |
| anonymous | public repos | `401` | `401` | sign-in routes | `401` |

A person's own tokens, and the MCP clients they connect, reach the same products
(`roll_access::USER_REACH`, held to the gate's rules by rolld's `auth::tests`): `/v1/mcp` lists
only those products' tools for them. `mcp` is among them for the upstream MCP servers that take a
person's own sign-in (docs/mcp.md, "A person's own sign-in"): they sign in to one, and its tools
run as them.

The 403 is:

```
403 {"error": "your account can use roll code, agents, projects, secrets, previews and search; this API is for roll's admins for now", "code": "operator_only"}
```

A route that takes a product's own credential (storage console sessions, tasks and stream API
keys) still passes with that credential in `Authorization`. An admin's session passes there too,
as the operator: a product that rebuilds a request (roll tasks, for its cell's leader) keeps the
gate's `Operator`, as it keeps a grant's (`rolld/tests/auth.rs` asks every such route with an
admin's session).

The dashboard treats a 401 as signed out only when the session, asked again, says nobody is
signed in: a signed-in person refused by one route stays where they are (a background call, the
tasks tenants for one, answers "none for you" quietly). It acts as one caller at a time: a
person's own sign-in (on `/signin`, or before it leaves for GitHub, Google or SSO) forgets an
operator token the browser kept. `/signin` takes the operator token only on a roll with no sign-in
set up yet (no email, provider, passkey or SSO), where it's the only way in; a public page's token
prompt always does. Either way in goes on to `return_to`, a path on the dashboard's own origin
(anything a browser would read as another host goes to `/dashboard`).

Every user gets a roll code owner of kind `user` named after their handle, created when the
account is (or on the next sign-in if roll code was off on that node). The handle is the invite's
`handle`, else the GitHub login, else the email's local part, made a valid owner name and made
unique with `-2`, `-3`, … against users and roll code's owners. Handles don't change in phase 1.
The one exception to a new owner is an invite that claims one ("Claiming an owner"): the account
holds that existing owner instead. `users.code_owner_id` is unique: one account per owner.

Workspace projects have an owner: the user who made them, or empty for those made with the
operator token. A user who isn't an admin lists, reads and changes only their own; admins and the
operator see all. Names are unique per owner, and a resource's place is per owner, so two users can
each put the same repository on their canvas (docs/workspace.md).

Tokens an admin minted for other owners while an admin stay those owners' tokens when the admin
flag is taken away: revoke them on those owners if needed.

With `ROLL_ADMIN_TOKEN` set and no `ROLL_DASHBOARD_ORIGIN`, CORS (with credentials) answers only
the dashboard's own origin, from `ROLL_WEB_URL`: never every local port, since a page there could
read the session's CSRF token.

## Rate limits

Counted durably in `throttle` (they hold across restarts and nodes) and only for things that
exist (a user, an invite, a challenge), so made-up input can't grow the table.

Each try is counted before it's checked, in the same write as the check, so tries sent in
parallel (to any node) can't get past a limit.

- Sign-in mails sent: 5 per address per hour. Past it, `POST /email/start` answers the same 202
  and sends nothing.
- Sign-in mails to addresses with no account and no invite (people joining by their domain,
  [Who can sign in](#who-can-sign-in)): 60 an hour, all together. A made-up address at an open
  domain costs a mail and leaves a send counter, so those are few, and the counters an hour old
  are deleted with each one. In [the beta](#the-beta) anyone may ask, so those mails are 300 an
  hour all together and 20 an hour per network (`beta-from:<network>`, a /24 or /48; swept the
  same way); an address an admin let in isn't counted. A sign-in link is 256 random bits: a wrong one isn't counted.
- Wrong email codes: 5 per code (then it's dead), and 10 per user per 15 minutes across codes
  (then every code is refused until the window passes).
- Wrong TOTP or recovery codes: 10 per user per 5 minutes.
- SSH connections to roll apps' listener that ended without signing in after offering a key (or
  a username that can't be one): 30 per client address per 10 minutes (`ssh:<ip>`), counted once
  a connection; past it every key is refused from there ([SSH keys](#ssh-keys)). Rows past their
  window are removed, at most once a minute.
- A TOTP code is accepted once: its time step must be newer than the last one accepted.
- Request-rate limits per client address are Cloudflare's (a rule on `/v1/accounts/*`).
- Known limit: anyone can start challenges for an address and spend that user's 10 wrong codes
  per 15 minutes, holding off their email sign-in for the window (GitHub, Google and recovery
  codes still work). Cloudflare's per-address rule bounds how fast.

## Sign-in flows

### Invite

1. The operator or an admin adds a person by their email ("Add person" on `/dashboard/people`,
   which opens to the operator's token as to an admin's session; `roll accounts invite <email>`;
   `POST /v1/accounts/invites`). roll mails a link `<web>/signin?invite=<token>` and returns the
   token once. The CLI prints where to sign in, never the token: `--link` prints the link (it holds
   the token), for a roll with no mail, to hand on privately.
2. The person signs in with that address, with or without the link: the account is created when
   a sign-in proves the invite's email (a mail arrived there, or GitHub's primary verified email
   or Google's verified email is it). Proving the address is all an invite asks, so the newest
   valid invite for an address is found by the address when no token came
   (`Accounts::invite_for`). With the link, the dashboard passes its token as `invite`, which
   also fills in the address.
3. The invite is used up in the same write that creates the user.

### Claiming an owner

The operator's token can make roll code owners and work in them (machines, sandboxes, the
gateway, projects) with no account behind them. Bots, a chat with one and a person's own settings
are a person's, and the token isn't one. An invite can make the person who signs in hold such an
owner, so the operator becomes that person without losing what they made:

1. An admin or the operator's token invites with `handle` naming an existing roll code owner of
   kind `user` that no account holds (`roll accounts invite <email> --admin --handle <owner>`;
   "Sign in as yourself" on the dashboard, below). The invite says `claims: true` and keeps the
   owner's id (`invites.claim_owner_id`). A handle that names no owner is a new owner's name, as
   before. Refused with 409 when the name is an org's (`owner_org`), an account holds it
   (`owner_held`), or the account holding it is turned off or deleted (`owner_suspended`). A
   session making one needs sudo mode, as making an admin does, and every other admin gets an
   alert ("an invite that claims the roll code owner …").
2. When a sign-in proves the invite's email (any way an invite is used), the account is created
   with that owner as its `code_owner_id` and its handle as the account's, in the write that uses
   the invite up, which checks again that no account holds it (409 `owner_held`; and
   `owner_changed` when roll code's owner by that name is no longer the one the invite named).
   No new owner is made. The audit log's `user.create` says `via: "invite"` and `owner: {id, name}`.
3. From then on the owner is that person's like any account's: sessions, `SignedIn.code_owner`,
   roll code's caller, offboarding (turning the account off cuts the owner off: its tokens and
   machine links end, the ones the operator made too) and deletion all go by `code_owner_id`.
   Handles don't change in phase 1, so there's no rename to follow.

Only the admin routes make an invite, and only an invite claims: SSO's provisioning, SCIM and
joining by domain always make a new owner.

The dashboard: while the browser holds the operator's token and nobody is signed in, the
sidebar's Bots spot says "Bots are a person's. Sign in as yourself, you stay admin.", and the
account menu has "Sign in as yourself". Both open `/dashboard/people?yourself=1`: an email, the
handle of the owner being worked as (offered while no account holds it), admin as now; it makes
the claiming invite, drops the operator's token from the browser and signs in with GitHub (or the
invite's sign-in page when GitHub isn't set up).

### Email link or code

One mail carries a link and a six-digit code; either signs in, and using one spends both.

1. `POST /v1/accounts/email/start {email, invite?, return_to?}`. The answer is the same whether
   or not the address has an account: `202 {challenge}`, with a browser-binding cookie
   (`__Host-roll_email`, 10 minutes). The mail goes out only to a user's address, the address of
   a valid invite, or an address whose domain is open to join. An address outside the allowed
   domains is refused by its domain alone (`403 domain_not_allowed`).
2. The link, `<web>/signin?link=<token>`: the dashboard takes the token off the address bar and
   posts it, `POST /v1/accounts/email/link {link, confirm?}`.
   - In the browser that asked for the mail (its cookie matches): the session, at once, with
     `return_to` (where the start said the person was going).
   - In any other browser: `200 {status: "confirm", email}`, with nothing spent. The page asks
     "Continue as <email>?", and `confirm: true` signs in. So a link someone else sent never
     signs a browser in to their account unseen (the sign-in CSRF the JSON rule below guards
     codes against), and a mail scanner that opens links doesn't spend it.
   - `400 {code: "bad_link"}` for a used, expired or unknown link.
3. Or the code: `POST /v1/accounts/email/verify {challenge, code}`, the session cookie and the
   session. While the code screen is open, the dashboard asks for the session every few seconds,
   so opening the link in another tab moves the first one on too.

The code that confirms it's you (sudo mode) is a mail with a code alone: nothing is signing in.

### Signing up from an agent

Someone pastes one sentence from roll's home page into their coding agent ("Read
https://roll.sh/SKILL.md and set me up on roll."), and the agent does the rest
(`apps/dashboard/public/SKILL.md`, `src/agents.rs`):

1. `roll login <api> --email <address>` starts a device request as any CLI does
   ([permissions.md](permissions.md#signing-the-cli-in)) and names it in
   `POST /v1/accounts/agent/start {email, user_code}`. It prints what to tell the person and
   returns, since an agent's shell doesn't wait while someone reads their mail. What's needed to
   finish is kept in `pending-login.json` beside the CLI's logins (0600), for ten minutes.
2. The answer is `202 {challenge}` whoever's address it is; what's mailed differs.
   - **Someone new** (their domain is open to join, or the beta) gets a six-digit code, under the
     same hourly limits as a sign-in's mails.
   - **Someone with an account, or an invite waiting** (it may claim an owner with things in it),
     gets a mail that says to open the link their agent gave them. There's no code in it and no
     link, or anyone could have roll mail a stranger a link that lets them in.
3. `roll login --code <code>` posts `agent/verify`: the account is made (`beta_requested` puts them
   on the list instead) and the device request is allowed as them (`agents::Devices`, which rolld
   gives roll-access's `oauth::allow_newcomer`). The connection has full access for 90 days, as the
   consent screen starts from: the account is a minute old, empty and theirs alone. Only roll's own
   CLI can be let in this way, the token policy's client list, lifetimes and approvals hold, and
   they're mailed about it as for any connection.
4. `roll login --wait` is for whoever opened the link and pressed Allow.

An agent's code signs no browser in, and a browser's lets no agent in (`email_codes.device`). An
account made between the mail and the code, or one the account policy asks a second factor of, is
connected in the browser (`409 approve_in_browser`): the code never reaches an account that existed.

### Who can sign in

Whose addresses have accounts that work (`src/domains.rs`; "Who can sign in" on
`/dashboard/people`; `PUT /v1/accounts/domain-policy {domains, open, beta}`, sudo mode).

- **`domains`**: the only email domains that sign in (`["roll.sh"]`; none listed: any address).
  A domain is the whole of what follows the `@`: no subdomain passes. An address anywhere else
  is never added (`POST /invites` is 403 `domain_not_allowed`), gets no sign-in mail, makes no
  account through a provider, and gets no session by any way in, SSO and passkeys included
  (`issue_capped` asks). An account that already has such an address stops while the list
  stands, as a disabled one does: `Accounts::resolve` and `Accounts::person` ask on every
  request, so its sessions and its tokens stop at once, and work again when the list takes its
  domain back. A move to an address outside the list is refused. SCIM can still make such an
  account; it stays stopped.
- **`open`**: anyone with an address at a listed domain gets an account at their first sign-in,
  never as an admin (`invited_by` `domain`; `user.create` with `via: "joined"`). The domain is
  all that vouches for them, so the address must be theirs today: a mail that reaches it (the
  link or the code), or Google when its Workspace for that domain signed them in (the ID token's
  `hd` is the address's domain). GitHub, or a personal Google account that verified the address
  once, doesn't join them (`?error=email_first`: sign in by email first, then link it). Off (the
  default), only people an admin added sign in. It needs a domain listed, and none of them a
  public mail domain (gmail.com…): 400 `domains`.
- **`beta`**: anyone else can ask to join, whatever their domain ([The beta](#the-beta)). The
  list then stops nobody (an account it had stopped works again): it only says whose people
  `open` lets straight in. Off by default, and absent from the answer while it's off.
- An admin's own address must stay on the list (400 `lockout`; the beta takes any). The operator's token is never
  held to it, so a wrong list is always fixable.
- An address outside the list is told that it can't sign in to this roll, and no more:
  `GET /v1/accounts` doesn't say which domains are let in (it does say whether the beta is on). Admins and members are told the
  domains (adding a tester, moving an address).
- Other admins are mailed the change ([Admin alerts](#admin-alerts)).

### The beta

With `beta` on, someone new signs in to ask for a place, and an admin lets them in
(`src/beta.rs`; "Beta list" on `/dashboard/people`).

1. The sign-in page says roll is in beta. Someone with no account, no invite and no open domain
   proves their address like anyone else: a link or code by email (the mail says "Join the roll
   beta"), GitHub or Google.
2. That puts them on the list, not in: 403 `beta_requested` (`?error=beta_requested` after a
   provider), no session, and the page says "You're on the list". They're mailed that once.
   Coming back answers the same and mails nothing.
3. An admin lets them in or declines. Neither needs sudo mode, as inviting someone doesn't. Let
   in, they're mailed; their next sign-in makes their account, never as an admin (`invited_by`
   `beta`; `user.create` with `via: "beta"`), and unlike an invite it doesn't run out. Declined,
   they aren't told: they read that they're on the list. A declined person can be let in later,
   or removed (they can ask again).
4. Admins are mailed that people are waiting with the first new name in a day, and not again for
   24 hours, however many ask.

A row goes when its address gets an account by any way in, when an admin removes it, or a year
after it was made (`prune_beta`, which rolld runs now and then). Turning the beta off keeps the list, but nobody
new gets on it and nobody let in can join until it's on again.

### GitHub and Google

1. `POST /v1/accounts/oauth/{provider}/start {intent, invite?, return_to?}` answers
   `{url}` and sets a short browser-binding cookie (`__Host-roll_oauth`, 10 minutes). The
   dashboard then navigates the window to `url`.
2. The provider sends the browser to `GET /v1/accounts/oauth/{provider}/callback?code&state`.
   roll checks the state (single use, 10 minutes, made for this browser's cookie), exchanges the
   code with the PKCE verifier (S256), and reads the verified email:
   - GitHub (scope `read:user user:email`): the user's id and login from `GET /user`, and the
     email marked `primary` and `verified` from `GET /user/emails`. A login renamed on GitHub
     since it was linked is updated on the next sign-in or link with it (roll previews tells a
     change's author apart by it).
   - Google (OpenID Connect, scope `openid email profile`): the ID token from the token endpoint
     (received directly over TLS, so its signature isn't checked; `iss`, `aud`, `exp` and the
     nonce are), with `email_verified` true.
3. It then redirects (303), with the session cookie set, to `<web><return_to>` (default
   `/dashboard`), or to `<web>/signin?step=second_factor&return_to=<return_to, encoded>` when
   the user owes a second factor. A failed sign-in goes to `<web>/signin?error=<code>`; a failed
   link goes to `<web><return_to>` with `error=<code>` added to its query:

| `error` | meaning |
| --- | --- |
| `state` | the state is unknown, used, expired, or from another browser |
| `provider` | the provider refused or failed |
| `unverified_email` | no verified email |
| `not_invited` | no account has this identity, and nobody added its address |
| `domain_not_allowed` | the address is outside the allowed domains |
| `beta_requested` | someone new while the beta is on: they're on the list ([The beta](#the-beta)) |
| `email_first` | the address's domain is open to join, but this provider doesn't prove the address is theirs today: sign in by email first |
| `invite_email` | the invite is for another email address |
| `invite_invalid` | the invite is used, revoked or expired |
| `owner_held`, `owner_changed` | the invite claims a roll code owner an account holds now, or one that changed ("Claiming an owner") |
| `link_required` | an account has this email: sign in another way, then link the provider in settings |
| `linked_elsewhere` | (linking) this identity belongs to another account |
| `other_account` | (confirming) this identity isn't the signed-in person's |
| `disabled` | the account is disabled |

A sign-in with an identity no account has never joins an existing account by email: linking
needs the person signed in (`intent: "link"`).

`return_to` must be a path starting with `/` (not `//`); anything else becomes `/dashboard`.

### Visitors

A product may gate what it serves on GitHub or Google vouching for someone who has no account
here (roll apps' `access.sso`). `GET /v1/accounts/oauth/{provider}/visit?r=<request>&orgs=1`
(public; `r` is the product's own request, at most 2048 URL-safe characters, kept as it came)
starts the same flow as a sign-in, with a browser-binding cookie of its own (`roll_visit_oauth`,
so a visit and a sign-in to roll in two tabs don't undo each other), the same state, PKCE and
checks, but as a visit (`intent` `visit`, or `visit_orgs` when `orgs=1` asks GitHub for `read:org` too).
The callback reads the verified email (and for `visit_orgs`, the logins of the organisations from
`GET /user/orgs`, the first 100) and hands them, with `r`, to the `VisitGate` rolld set
(`Accounts::set_visit_gate`): its answer is where the browser goes (303), or why not, shown on a
403 page of roll's own (never the dashboard's sign-in, and never an `?error=` redirect; a callback
that comes back with the visit's cookie and no sign-in's, whatever went wrong, is a visit's). No
account is made, no session is issued, no identity is linked, and nothing is recorded as a
sign-in. Google's `hd` (the Workspace domain) goes with the email. `Accounts::visit_url` builds the start's URL for a product.

A visitor from an organisation with an SSO connection (`provider` `sso`, roll apps' `provider:
"sso"`) starts at `GET /v1/accounts/sso/visit?r=<request>` (public): a page of roll's asks their
work email, and `&email=` picks the connection that answers for its verified domain (no
connection, throttled, a request the product didn't sign or that expired (`VisitGate::plausible`,
asked before anything is counted or written), or the provider not answering: the page again,
saying so). Visits count in buckets of their own (`sso-visit:` an email's and a connection's, 30
an address in ten minutes), never a sign-in's, so a flood of them can't lock a company's people
out of roll. Then it's that
connection's flow (the same throttles, state, PKCE, nonce and ID token checks, a verified email in
the connection's domains, Google's `hd`) with the visit's cookie and `intent` `visit`, and the
callback hands the gate a `Visitor` of provider `sso`, subject `<connection>:<sub>`, and `groups`:
the ID token's `groups` claim (strings, lower case, at most 200). The callback takes the state
bound to either of the browser's cookies (a sign-in's or a visit's). No account is made or
linked, and a connection's `enforce` doesn't apply: a visit isn't a sign-in to roll.
`Accounts::sso_vouches(connection, email)` says whether a connection still answers for an
email's domain: roll apps asks it at each visitor session's recheck.
`flows.rs::a_visitor_signs_in_through_their_organisations_sso`.

### SSO (a company's OpenID Connect provider)

Okta, Entra ID, Google Workspace, JumpCloud or any OpenID Connect provider signs people in, chosen
by their email's domain, as Linear's, Vercel's and GitHub's enterprise sign-in do.

- **Back-channel logout** (OIDC Back-Channel Logout 1.0, Okta's and Entra's "sign out
  everywhere"): register the connection's `backchannel_logout_uri`
  (`<api>/v1/accounts/sso/{id}/backchannel-logout`) at the provider, and when a person signs out
  there (or an admin ends their sessions), the provider posts a `logout_token`. It's verified as an
  ID token is (the provider's keys, issuer, roll's client as audience, `exp`), must carry the
  back-channel logout event and no `nonce`, name a `sid` or a `sub`, and is used once (`jti`, kept
  until it expires). The sessions this connection signed in end: the one with the provider's
  `sid` (kept on the session at sign-in), else every one of the person (`sub`). A form body, by
  the spec: the one write here that isn't JSON, safe because it reads and sets no cookie and only
  the provider's signature counts. Each one is in the person's security log (`session.end`).
- **Session length** (`PATCH /v1/accounts/sso/{id} {session_hours}`, 1 to 720; 0 takes it off), as
  Okta's and Google Workspace's: a session the connection signs in lasts at most that long (kept
  past a second factor, as `sessions.cap_ms`), then the person signs in through it again. A
  shorter length applies at once to the sessions it already signed in; sign-ins another way keep
  roll's 30 days. "Sessions last" on the account page.
- **A connection** (admin): `POST /v1/accounts/sso {name?, issuer, client_id, client_secret,
  domains, enforce?, provision?}`. The issuer's discovery document must answer and name the same
  issuer before it's saved; roll keeps the issuer as the document states it (with or without a
  trailing `/`: what its ID tokens carry). The answer has the `redirect_uri` to register at the
  provider (`<api>/v1/accounts/sso/{id}/callback`). The client secret is sealed (`ROLL_SECRET_KEY`
  is required) and never returned. A domain has one connection; public mail domains (gmail.com,
  outlook.com…) are refused.
- **Domains are proven** before they do anything: a TXT record at `_roll-sso.<domain>` with the
  connection's value (`dns` in the answer), then `POST /v1/accounts/sso/{id}/verify`. Only
  verified domains route sign-ins, link accounts, provision people or enforce. Records are read
  over DNS-over-HTTPS (Cloudflare's, or `ROLL_ACCOUNTS_DOH`). Dropping a domain from a connection
  unverifies it and removes its people's links there.
- **Signing in**: the dashboard asks for an email; `POST /v1/accounts/sso/start {email, invite?,
  return_to?}` answers the provider's authorize URL (code flow, PKCE, a nonce, `login_hint`) and
  the browser cookie, as GitHub's and Google's do (at most 10 starts per address in ten minutes,
  600 per connection a minute). roll trades the code (`client_secret_post`, or Basic where the
  provider only takes that), then checks the ID token with roll-oidc against the keys the
  discovery document names: signature, issuer exactly, audience (its client id; `azp` when there
  are several), times, and the nonce. Discovery and keys are reused for ten minutes (a provider
  that didn't answer, for one); a token signed by a key roll hasn't seen reads the keys again,
  once. Only an email the provider says it verified, in plain ASCII, in a verified domain of the
  connection, counts. Entra ID doesn't send `email_verified`: its optional claim `xms_edov` (the
  domain's owner verified the address) counts instead. Google's issuer also vouches for consumer
  accounts, so its token must carry `hd` (the Workspace domain), one of the verified domains.
- **Who it is**: a person linked before, while their account's email is still in the
  connection's verified domains; else the account with that email, linked now, unless it's an
  admin's (`link_required`: admins link from their own session, `POST /v1/accounts/sso/start
  {intent: "link"}`, and the provider must sign in the account's own address) or it's linked
  there to another subject already (`linked_elsewhere`: an address reassigned at the provider;
  the person or an admin removes the old link, `DELETE /v1/accounts/me/identities/sso:<id>`).
  With no account, an invite, or `provision: true` makes one (never an admin). TOTP still applies
  to people who turned it on.
- **Enforced** (`enforce: true`): people of its verified domains sign in only through the
  provider. Turning it on (or verifying a domain while it's on) ends their sessions that didn't
  come from SSO. An email code is refused at once (`403 sso_required`, decided by the domain
  alone, so it says nothing about whether the address has an account); GitHub, Google, or an
  email code that reaches a session is refused there, and so is a second factor owed by a
  sign-in that began another way. The operator's token is never refused, so an outage at the
  provider never locks roll out.
- The provider is fetched only through a client that refuses private addresses (and IP
  literals), uses no proxy, follows no redirects and bounds every answer
  (`ROLL_ACCOUNTS_SSO_ALLOW_PRIVATE=1` allows private addresses, and plain http, for local
  development and tests only). Failures are logged with their detail; the browser is told only
  that the provider didn't answer.
- Removing a connection deletes its people's links; their accounts stay and sign in other ways.
- **Enterprise-managed authorization** (`PATCH /v1/accounts/sso/{id} {ema: true}`, off by
  default): see below.

#### Enterprise-managed authorization

MCP's Enterprise-Managed Authorization (formerly Cross App Access; the IETF's Identity Assertion JWT
Authorization Grant, "ID-JAG"): a person signed in to roll through their organisation's provider
gets their token at another app (an MCP server roll's gateway fronts) without a browser, because
the provider vouches for them there. roll's MCP gateway is the client (docs/mcp.md, "Through a
person's enterprise sign-in"); roll accounts holds the provider's half (`roll_accounts::ema`).

- **Off until a connection's admin turns it on** (`ema: true`). Only then does its sign-in ask for
  `offline_access`, and only then does it keep anything from the provider: the refresh token (what
  mints a fresh ID token later; providers' ID tokens last about an hour) and the ID token. They're
  sealed with `ROLL_SECRET_KEY` (a key of their own) on the session's own row
  (`sessions.sso_grant`), bound to the session, the person and the connection. A second factor
  passed seals them again for the session that replaces it.
- **They end with the session**: sign-out, an admin or the person ending it, a back-channel logout,
  an admin or SCIM disabling the person, deletion and expiry all delete the row. Turning the
  toggle off or removing the connection clears them from every session at once. Whoever holds what
  was made from them is told (`Accounts::on_sso_ended`: rolld's MCP gateway drops the tokens they
  gave), and checks again on every use anyway.
- **An ID-JAG** (`Accounts::id_jag`): for a person signed in through the connection, in the
  session the request came from (a token of theirs: their newest live session from it). A fresh
  ID token (the kept one while it has a minute left, else one its refresh token mints, checked as
  a sign-in's is and for the same subject, the rotated refresh token kept), then RFC 8693's token
  exchange at the provider's token endpoint as roll's client there: `subject_token` the ID token,
  `requested_token_type` `urn:ietf:params:oauth:token-type:id-jag`, `audience` the other app's
  authorization server, `resource` its MCP server. One exchange per session at a time on a node,
  so a rotating refresh token is used once. A provider that gives no refresh token: the ID token
  from sign-in while it's fresh, then none (the gateway falls back to Connect).
- **Refusals**: the provider's error code at most, nothing else it says. A refresh it refuses with
  `invalid_grant` (the person was signed out or the grant withdrawn there) drops what was kept.
- **Never shown**: no route answers what's kept or an ID-JAG, and neither is logged or printed
  (`Debug` redacts both). The provider is fetched through the same guarded client as sign-in.
- **At the provider** (Okta's Cross App Access): the connection's app is the requesting app, and
  the other app's authorization server is a resource app it may get ID-JAGs for; the admin enables
  the token exchange grant and refresh tokens for roll's app.

The same provider can sign people's agents in too (enterprise sign-in, docs/permissions.md,
"Enterprise identity providers"): an enterprise identity provider with `sso` set to the
connection's id vouches for the connection's verified domains, as they are at each sign-in
(`roll_auth::Sessions::sso_trust`), so a domain is proven once for both. On the account page each
connection says whether agents sign in through it too, and "Use for agents too" adds it (one click,
once its domains are proven); "Stop" takes it away.

### SCIM (the provider manages its people)

A connection's provider (Okta, Entra ID, JumpCloud) creates, updates and deactivates its people
over SCIM 2.0 (RFC 7643 and 7644), so someone who leaves loses roll at once.

- An admin makes the connection a token: `POST /v1/accounts/sso/{id}/scim` answers `{token,
  base_url}` once (`rlp_…`, kept as a hash; a new one replaces it, `DELETE` turns SCIM off). The
  provider uses `base_url` (`<api>/v1/accounts/scim/v2`) and sends the token as `Authorization:
  Bearer`. It's looked up on every request.
- The token is checksummed like roll's other secrets (`rlp_`, 34 random base32 characters and 6
  of CRC-32), so leak scanning finds it: one found in a landing or reported by GitHub's secret
  scanning stops at once (`Accounts::revoke_leaked_scim`, registered with roll-access's
  `Access::on_leaked`), the audit log has it, and the connection shows where it was found
  (`scim_leaked`) until an admin makes a new token. Tokens made before checksums still work.
- It reaches only people whose email is in the connection's verified domains, and never an
  admin (admins are managed in roll): anyone else is a 404 to it. It never changes an email.
- A person's roll address is their primary email (`emails`), else a `userName` that is an email.
  The provider's `userName` (Entra's userPrincipalName, say) is kept beside it: map the work email
  to `emails[type eq "work"].value` in Entra. Filters: `userName eq` (the provider's userName or
  the address), `externalId eq`, `emails.value eq`; `startIndex` and `count` (up to 200) page,
  in the database.
- `GET /Users`, `GET /Users/{id}`, `POST /Users` (a new person in its domains, never an admin,
  made in one write; 409 `uniqueness` when the email has an account, which the provider then finds
  by filter; `Location` on the 201), `PUT` and `PATCH /Users/{id}` (name, `externalId`,
  `userName`, `active`: `"False"` and `false` both count, anything else is a 400; `remove` of what
  roll keeps nothing of is fine), `DELETE /Users/{id}` (deactivates). `ServiceProviderConfig`,
  `ResourceTypes` and `Schemas` describe this (no bulk); any other path is a SCIM 404.
- **Groups** (docs/members-v1-1.md, "SCIM Groups") are off for each connection until an admin
  turns them on (`PATCH /v1/accounts/sso/{id} {groups: true}`, D18); while off, `/Groups` is a SCIM
  404 and `ResourceTypes` and `Schemas` describe users only. Turning them on imports nothing (the
  provider pushes on its next sync); turning them off stops changes and keeps the groups as they
  are (the operator may then delete them); removing the connection deletes its groups.
  - Each SCIM group is one roll group of the connection (`scim:<connection>`, its `id` the group's
    `grp_…`), made by `POST /Groups` (`displayName`, `externalId?`, `members?`; 409 `uniqueness`
    for a name the connection has). roll never links one to an existing group by name. The provider
    keeps its members; roll gives it roles on projects (docs/workspace.md, "Groups").
  - `GET /Groups` (`filter=displayName eq`, `externalId eq` or `id eq`; `startIndex`, `count` up to
    200, paged in the database; a page never carries members), `GET /Groups/{id}` (with `members`
    unless `excludedAttributes=members`), `PUT /Groups/{id}` (name, `externalId` and members
    replaced in one write), `PATCH /Groups/{id}` (`add`, `remove` and `replace` on `members`,
    `displayName` and `externalId`, Entra's `members[value eq "usr_…"]` remove path and Okta's
    whole-list `replace`, in order, in one write), `DELETE /Groups/{id}` (204: its members and
    project roles go).
  - Members are the `usr_…` ids `/Users` gave the provider. Someone the connection doesn't reach
    (outside its domains, an admin, an unknown id) is skipped and counted in the audit row
    (`scim.group.create`, `scim.group.update`, `scim.group.delete` with `added`, `removed`,
    `skipped`), never an error.
  - A person taken out of a group loses its roles on their next request, on every node; their
    tokens confined to a project they no longer reach are revoked after the write, and what they
    made stops by `maker_reaches`.
  - Bounds: a body is read up to 256 KiB (413 `tooLarge` past it, nothing parsed); at most 1,000
    member values of at most 64 bytes in one request, 100 operations in a `PATCH` and 256 bytes a
    path (400 `tooMany` or `invalidValue`; a path that isn't `members`, `members[value eq "…"]`,
    `displayName` or `externalId` is 400 `invalidPath`); a group holds at most 10,000 people (400
    `tooMany`, nothing applied). A `PUT` and a `POST` carry at most 1,000 members too, so a provider
    syncs a bigger group with `PATCH` adds (Okta and Entra send members in batches far below this).
  - A person whose address leaves the connection's verified domains stays in its groups until the
    provider takes them out, and SCIM no longer reaches them, so it can't: the operator turns the
    connection's SCIM groups off and takes them out in roll (not swept on its own yet).
- Deactivating is roll's own disable, done every time it's asked (a retry finishes cutting off
  what a failure left): the person's sessions end, and their roll code owner (its tokens and
  machine links) is cut off. Their own roll tokens and connections pause with the account, and
  come back if it's reactivated. What was handed out on their say ends ([Offboarding](#offboarding)):
  their leases are revoked, their one-time shares end and sandboxes holding values they copied
  stop. SCIM reactivates only an account it deactivated: one an admin disabled stays so (403
  `admin_disabled`).

### Second factor

When the user has TOTP on, every sign-in (email code or OAuth) ends at level `mfa`.
`GET /v1/accounts/session` then says `mfa_required`, and the dashboard asks for a code:
`POST /v1/accounts/signin/totp {code}` or `POST /v1/accounts/signin/recovery {code}`.

A passkey (below) gives the second factor too: `methods` lists `passkey` when the person has one.

### Passkeys

Passkeys (WebAuthn Level 3, `src/passkeys.rs`) sign a person in without a code, and can't be
phished: a passkey works only on roll's own site.

- **Made** on the account page: `POST /v1/accounts/me/passkeys/options` answers `{id, publicKey}`
  for `navigator.credentials.create`, and `POST /v1/accounts/me/passkeys {id, name, credential}`
  keeps it. The options ask for a discoverable credential, ES256, EdDSA or RS256 (2048 bits and
  up), and no attestation: roll trusts no attestation statement (whatever `fmt` a browser sends,
  it's ignored), so any authenticator works and none is vouched for. At most 20 per person.
- **On its own** (`POST /v1/accounts/signin/passkey/options` with no session, then
  `POST /v1/accounts/signin/passkey {id, credential}`): any passkey the browser holds for roll
  (user verification `required`) signs its person in, as both factors, TOTP on or not (GitHub
  counts a passkey the same way). An authenticator that didn't verify the person (no PIN or
  biometric) is refused. An enforced SSO domain still signs in only through its provider.
- **Autofill** (GitHub's and Google's): where the browser offers it (WebAuthn conditional
  mediation), the sign-in page asks for those options as it loads and keeps a conditional request
  open, and its email field is `autocomplete="username webauthn"`: the browser lists the person's
  passkeys among the field's suggestions, and picking one signs in. "Sign in with a passkey"
  cancels that request first (a browser runs one at a time). Checked in Chromium with its virtual
  authenticator (`users-live/autofill-shot.sh`).
- **As the second factor** (the same two routes with a session owing one): the person's own
  passkeys, user verification `preferred` (presence is enough on top of the first factor).
- A challenge is used once, within five minutes, and only for the sign-in it was made for: one
  made for a second factor never signs anyone in on its own, and one made without a session
  never finishes someone's second factor.
- Checked every time: the ceremony type, the challenge, the origin (the dashboard's,
  `ROLL_WEB_URL`; never inside another site's frame), the RP id hash (the dashboard's host), user
  presence, the signature over the authenticator data and the client data's hash, and the sign
  count: a count that doesn't go up when either side counts means a copied key, refused (synced
  passkeys count 0 and stay there). `synced` shows whether the passkey is backed up across the
  person's devices (the authenticator's `BS` flag).
- Everything from the browser is hostile: the CBOR reader takes definite lengths only, believes
  a length or count only as far as the bytes present hold it, and stops at a small depth; a
  credential id is at most 1023 bytes; the blobs at most 16 KiB.
- **Hardware keys only** (`src/attestation.rs`), for a company that requires its people's passkeys
  on authenticators it chose: an admin lists models (`PUT /v1/accounts/passkey-policy {require,
  models: [{aaguid, name, roots: [PEM]}]}`, sudo mode; "Hardware keys only" on the account page).
  With `require` on, registration asks for `direct` attestation and keeps a passkey only when its
  `packed` statement is verified (WebAuthn §8.2): the signature over the authenticator data and the
  client data's hash by the attestation certificate; that certificate's version 3, OU
  "Authenticator Attestation", not a CA, its FIDO AAGUID extension matching the authenticator data;
  and its chain to one of the model's roots (webpki, at the current time). A self-attested or
  unattested authenticator, an unlisted model, or another maker's chain is refused; the passkey
  shows its model's name. A passkey that proved no listed model (made before, or its model taken
  off the list) stops signing in while the policy is on; codes still work. An unverified AAGUID is
  the authenticator's own say-so, so the list is never checked against one. Other formats (`tpm`,
  `android-key`, `apple`, `fido-u2f`) are refused under the policy for now.
- Anonymous challenges are throttled per address (60 every 10 minutes). Passkeys need
  `ROLL_WEB_URL` (503 `{code: "passkeys_off"}` without it); `GET /v1/accounts` says
  `providers.passkey`.
- A refused passkey sign-in is in the passkey owner's security log (by `anonymous` when no
  session owed a second factor); adding, renaming and removing one are there too.

### SSH keys

A person's SSH public keys (`src/ssh_keys.rs`) sign them in to roll apps' SSH listener
(docs/apps/README.md, "Plain SSH, scp and rsync": their own `ssh`, `scp`, `sftp` and `rsync` to an
instance). Only public keys come to roll.

- `GET /v1/accounts/me/ssh-keys` lists them (`{ssh_keys: [{id, name, fingerprint, kind,
  public_key, created_at, last_used_at, verified}]}`); `DELETE /v1/accounts/me/ssh-keys/{id}`
  removes one (204). The account page's "SSH keys" lists, adds and removes them when roll has
  the listener.
- Adding one proves the person holds its private half, as GitHub's verified keys do (a public
  key is public: GitHub shows everyone's, and without the proof anyone could add someone else's
  and have its connections counted as theirs). Both steps are sudo mode, as a passkey's are:
  - `POST /v1/accounts/me/ssh-keys/challenge {public_key}` (the line of an `id_….pub` file)
    answers `{nonce, namespace: "roll-ssh-key", expires_at, command}`: a fresh random nonce for
    that person and that key's fingerprint, good for 10 minutes and once, and the line that signs
    it, `printf '%s' '<nonce>' | ssh-keygen -Y sign -n roll-ssh-key -f ~/.ssh/id_ed25519` (the key
    type's usual file). roll keeps only the nonce's SHA-256 and SHA-512; a newer challenge for the
    same key replaces it, and a person has at most 20 waiting. `roll apps ssh-key-sign <nonce>
    [-i <key>]` runs that `ssh-keygen` itself (default: the first of `~/.ssh/id_ed25519`,
    `id_ecdsa`, `id_rsa`), or prints the line when there's no key file.
  - `POST /v1/accounts/me/ssh-keys {public_key, signature, name?}` adds it (201; `name` defaults
    to the line's comment, at most 64 characters) when `signature`, the armored `-----BEGIN SSH
    SIGNATURE-----` that `ssh-keygen` printed, verifies (`src/sshsig.rs`, OpenSSH's
    PROTOCOL.sshsig): version 1, signed by exactly the key being added, in the `roll-ssh-key`
    namespace (so a git commit's or another tool's signature never counts), hashed with `sha512`
    or `sha256`, over the nonce of the person's open challenge for that key, with Ed25519, ECDSA
    P-256/384/521 or RSA (`rsa-sha2-256`/`-512`; never SHA-1's `ssh-rsa`). Every length in it is
    checked against the bytes present. The challenge is used up in the same write that adds the
    key, so a replay finds nothing (400 `no_challenge`, as for a key with no challenge or an
    expired one); a signature that doesn't verify is 400 `bad_signature`. Neither error echoes the
    nonce, the signature or the key.
  - Proving a key already on the person's account marks it verified (201 with it). Proving one
    another account holds unverified moves it to the prover: the other account couldn't prove it.
    That account's person is told: an `ssh_key.removed` row in their security log (by `roll`)
    and a mail, both with the key's name and fingerprint only (never the key, never who proved
    it).
- An admin cutting a person off (docs/permissions.md, "Cutting a person off") removes every key
  of theirs and their waiting challenges (`Accounts::ssh_keys_cut_off`, rolld's `ssh_keys`
  hook), with an `ssh_key.removed` row in their security log naming the admin and the count.
  They can add keys again from a session that's still theirs (a cut-off with `sessions: false`
  leaves their sessions) or once they sign in again.
- Keys added before the proof existed stay, with `verified: false`, and the listener still
  accepts them, deprecated: from **2027-03-01** it signs in with verified keys only
  (`ssh_keys::UNVERIFIED_UNTIL_MS`, checked on every connection). The
  account page marks them and proves one with "Prove" (a challenge for that key, then its
  signature).
- Ed25519, ECDSA (P-256/384/521), RSA of 2048 bits or more, and security keys' (FIDO, as
  GitHub and GitLab take them: `sk-ssh-ed25519@openssh.com` and
  `sk-ecdsa-sha2-nistp256@openssh.com`, `ssh-keygen -t ed25519-sk`); not DSA, not certificates,
  never a private key (400 says to paste the `.pub` line). At most 20 a person. A key is on one
  account only (409 otherwise: it couldn't say who signed in).
- A security key signs as OpenSSH's PROTOCOL.u2f says (`sshsig.rs`): `SHA-256(application) ‖
  flags ‖ counter ‖ SHA-256(data)`, the flags and counter after the signature. Its proof must
  have been made with a touch: a signature without the user-presence flag is 400
  `bad_signature` ("wasn't touched"), as `ssh-keygen -Y verify` refuses it. The challenge's
  command names `~/.ssh/id_ed25519_sk` or `id_ecdsa_sk`.
- roll apps' SSH listener signs security keys in only with a touch, too: a signature without the
  user-presence flag is a failed sign-in, as sshd's is (`apps-control/src/ssh.rs`; russh is
  vendored with the field that hands it the flags, `vendor/russh/ROLL.md`).
- The listener finds a key by its SHA-256 fingerprint (as `ssh-keygen -lf` prints it) on every
  connection and asks for its person as they are now: a person who can't sign in any more
  (disabled, deleted, outside the allowed domains) has no key. What they may reach is decided by
  roll-access as their session would be, each time (docs/apps/README.md).
- Adding and removing one are in their security log; the keys are in their data export and go
  with a deleted account.

### Your data

A person exports everything roll keeps about them, as GitHub's account data export does (and as
the GDPR's right to portability asks): `POST /v1/accounts/me/export` answers one JSON file
(`Content-Disposition: attachment`, "Export your data" on the account page) with their account and
sign-in methods, sessions, passkeys (never a key), SSH public keys, the places they signed in from (when only:
roll keeps a hash of where), second-factor resets they asked for, their security log (the newest
1000 lines), and their roll tokens (names, rules and dates through `Audit::tokens`; never a secret
or its hint). It's sudo mode (a stolen cookie can't take it), and the export is in their security
log (`account.export`).

### Recovery

Someone who lost their authenticator app and their recovery codes asks an admin to reset their
second factor, as Okta's and Google Workspace's admins reset factors (`src/recovery.rs`):

- They sign in with their first factor (an email code, GitHub, Google), then, on the
  second-factor step, ask with a reason: `POST /v1/accounts/signin/reset-request {reason}` (a
  session owing a second factor; 1–500 characters). Their one pending request is answered again
  rather than a second made; three a day at most.
- Every other admin is mailed the request and its reason, with a link to the account page's
  "Second-factor resets". An admin checks it's them some other way (a call, in person: the email
  code alone got them this far), then approves or declines (sudo mode; never their own).
- Approving takes their TOTP and recovery codes away and ends their sign-ins waiting for one;
  their next sign-in is whole and they set it up again. They're mailed either way, and each step
  is in their security log (`recovery.request`, `recovery.approve`, `recovery.deny`).
- Passkeys aren't taken: one still works on its own.

### New sign-ins

As GitHub does, the first whole sign-in (nothing more owed) from a browser and network a person
hasn't signed in from before mails them: "A new sign-in to your roll account", with the browser
in words ("Firefox on Windows"), the address, and a link to their Recent activity. A stolen code
or link shows up in their inbox, not only in their security log.

- A place is the browser and OS from the User-Agent plus the network (an IPv4 /24, an IPv6 /48),
  kept hashed in `sign_in_places` (the newest 50 per person), so a new address at the same home
  or office isn't new.
- A person's first sign-in mails nothing, and neither does the first after this shipped (nobody
  is mailed for what they did before). Without mail configured nothing is sent.
- The mail goes out off the request, after the sign-in's answer.

### Second factor for everyone

As GitHub's organizations and Google Workspace require it: an admin turns on `PUT
/v1/accounts/policy {require_second_factor: true}` (sudo mode; "A second factor for everyone" on
the account page), and a person whose session has no second factor (no authenticator app on, no
passkey) reaches only `/v1/accounts…`, where they set one up; anything else is 403 `{code:
"second_factor_required"}` (rolld's gate asks, `roll_auth::Sessions::missing`, never
cached), and `GET /v1/accounts/session` says `second_factor_required` so the dashboard points them to
their account page. Once they have one, their session works again. A session their company's SSO
provider signed in passes (the provider checks). The operator's token and roll tokens aren't
sessions. Where roll acts for a person with no session at all (`roll_auth::ActAsPerson`: a
button they pressed in chat), `Sessions::acting_lacks` holds the policy against the person: one
without a second factor is refused, one whose company requires a passkey sign-in is refused (a
press isn't one), and one who signs in only through an SSO connection that enforces it passes, as
their sessions do.

### Phishing-resistant sign-in

As Okta's authenticator policy and Google's Advanced Protection: `PUT /v1/accounts/policy
{phishing_resistant: "admins" | "everyone"}` (sudo mode; "Phishing-resistant sign-in" on the
account page) holds those people's sessions to a passkey, because a lookalike page can relay an
email code or an authenticator app's code and can't relay a passkey.

- A session counts once it has used a passkey (`sessions.passkey_at`): signed in with one,
  finished its second factor with one, or confirmed it's you with one (sudo mode's
  `POST /me/reauth`). An SSO session counts too: the provider's own policy decides how it signs
  in.
- Until then it reaches only `/v1/accounts…` (to add a passkey and use it); anything else is 403
  `{code: "passkey_required"}`, from the same gate check as a missing second factor
  (`roll_auth::Missing::Passkey`), and `GET /v1/accounts/session` says `passkey_required` so the
  dashboard points them to their account page.
- An admin turning it on must be in a session that used a passkey (409 otherwise), or they'd hold
  their own session to it; the operator's token has no session to check.

### Allowed networks

As GitHub Enterprise's IP allow list: an admin lists the company's networks (`PUT
/v1/accounts/network-policy {on, networks}`: CIDRs or single addresses, at most 100; sudo mode;
"Allowed networks" on the account page), and a person's session is used only from them. rolld's
gate asks on every request with a session cookie (`roll_auth::Sessions::network_ok`, never
cached), with the client's address as roll-access reads it (`ROLL_TRUSTED_PROXIES`); an unknown
address is refused while it's on, and a session from elsewhere gets 403 `{code: "network"}`. A list
that leaves out the saving admin's own address is refused (400 `lockout`). The operator's token and
roll tokens aren't held to it (tokens have their own `ip_allow`).

### Idle timeout

The same policy sets how long an unused session lasts, as Okta's idle session lifetime:
`PUT /v1/accounts/policy {require_second_factor, idle_minutes}` (15 minutes to a week; absent:
roll's week). A session's last use is noted every five minutes, so the timeout holds to within
that. It applies at once to every session, on its next use. ("Sessions and second factors" on
the account page; a `PUT` sends the whole policy.)

### Admin alerts

As Google Workspace's alert center and Okta's admin notifications: a change to who's an admin or
how people sign in mails every other admin (`src/alerts.rs`, at most 50), saying what changed and
who did it (an admin by handle and address, or "the operator's token"), with links to the audit
log and People. The admin who made it isn't mailed. A stolen admin session that makes another
account an admin, or quietly turns enforcement off, is seen at once.

- Someone made an admin, or no longer one; an admin's account turned off; an invite that makes an
  admin or claims a roll code owner.
- The sign-in policy (`PUT /policy`: second factor, idle timeout, passkeys), allowed networks,
  hardware keys only, who can sign in (`PUT /domain-policy`).
- An SSO connection added, removed or changed (enforcement, provisioning, domains, its client
  credentials: what changed, never the secret), a SCIM token made or removed.

Without mail configured there are no alerts; the audit log has every change either way.

`max_session_hours` (1 to 720; absent: roll's 30 days) is the longest a session lasts after its
sign-in, however much it's used, as Okta's maximum session lifetime: a company that wants its
people to sign in every working day sets 8 or 12. It applies to sessions already open too, on
their next use. An SSO connection's own session length still holds when it's shorter.

### Sudo mode

As GitHub does, a change to how an account is reached needs the person to have proved who they
are in the last two hours: their sign-in (a session's start), or a confirmation since. A stolen
session cookie alone can't add its own passkey or authenticator app, unlink the owner's GitHub,
or make someone an admin.

- What needs it, from a person's own session: adding a passkey (`POST /me/passkeys/options` and
  `POST /me/passkeys`), removing one, adding an SSH key (`POST /me/ssh-keys/challenge` and
  `POST /me/ssh-keys`), setting up an authenticator app (`POST /me/totp`), unlinking
  a sign-in method, moving to another address, deleting the account. From an admin's session: changing a person's `admin` or `disabled`, an invite
  that makes an admin, and adding, changing or removing an SSO connection or its SCIM token. The
  operator's token has no session: it's exempt. Turning TOTP off and new recovery codes already
  take a code. Making a roll token from a session (`POST /v1/access/tokens`, a person's or an
  admin's) needs it too: roll-access asks `roll_auth::Sessions::fresh`, so a stolen cookie can't
  mint a long-lived token (a token a token makes is within that token). Linking a chat identity
  (`POST /v1/code/chat/links`, docs/code/chatops.md) needs it for the same reason: that Slack or
  Discord user acts as the account from then on. The account is mailed, and `chat.link` and
  `chat.unlink` are in its security log.
- Without a recent proof: 403 `{code: "reauth_required"}`. `GET /v1/accounts/me/reauth` says
  until when the session is fresh and how its person can confirm (`totp`, `passkey`, `email`,
  and the providers they sign in with: `github`, `google`, `sso`),
  and `POST /v1/accounts/me/reauth` takes `{code}` (TOTP or a recovery code), `{challenge, code}`
  (an email code from `POST /me/reauth/email`, sent to their own address; anyone else's code
  proves nothing) or `{id, credential}` (a passkey, from `POST /me/reauth/passkey/options`, only
  their own). A provider confirms through its own start (`POST …/oauth/{provider}/start` or
  `…/sso/start` with `intent: "confirm"`): the callback proves the session this browser holds when
  the identity is that person's own (`other_account` otherwise), and makes no new one. So whoever
  can sign in can confirm, with no mail and no passkey too. It's fresh for another two hours
  (`sessions.verified_at`).
- The dashboard asks in place: the change's call answers `reauth_required`, a "Confirm it's you"
  dialog (mounted by the app shell) takes the proof, and the call runs once more (`withReauth` in
  `lib/reauth.ts`, used by the accounts client, every product's `call` in `roll-api.ts` and roll
  secrets' calls, where it also takes `step_up_required`).
- Other products read the same freshness: rolld's gate puts until when the session is fresh on
  `roll_auth::SignedIn` (`fresh_until`, resolved with the session on every request, never cached;
  0 for anything that isn't a session). roll secrets' step-up asks it of a protected environment's
  riskiest calls (docs/secrets.md, "Step-up"), answering 403 `step_up_required`.
- Each confirmation, and each refused one, is in the person's security log (`reauth`).
- Approving a risky request is stricter than sudo mode (docs/permissions.md, "A fresh second
  factor"): two hours of freshness don't count. Each such approval takes its own proof, bound to
  it: a passkey challenge derived from the approval (`roll_auth::Sessions::fresh_factor`, kept in
  `passkey_challenges` under the purpose `approval:<binding>`, 5 minutes, once), or a TOTP code for
  someone with no passkey (its step used once, wrong codes counted as at sign-in). Recovery and
  email codes don't approve.

### Your address

A person moves their account to another address as GitHub does: the new address proves itself,
the old one is told.

- `POST /v1/accounts/me/email {email}` (sudo mode) sends a six-digit code to the new address
  and answers 202 `{challenge}`. `POST /me/email/confirm {challenge, code}` (sudo mode, the same
  person's session) moves the account in one write: `users.email` is the address sign-in codes,
  invites' matches and every mail roll sends go to, so the old address signs in no more. A code
  works once, for 10 minutes, five tries, as a sign-in code; a new change replaces the last.
- The old address then gets "Your roll account moved to another address", naming the new one.
- An address that already has an account gets a note ("Someone tried to move a roll account to
  this address") instead of a code; the answer is the same 202, so it doesn't say which.
- An address a company manages stays with it: SCIM-provisioned people (403 `managed`: their
  provider changes it), and a domain whose SSO connection enforces its sign-in, whether moving
  from it or to it (403 `sso_required`). Checked again at the confirmation.
- Five changes an hour per person (403 `throttled`), and the usual five mails an hour per address.
- Both calls are in the person's security log (`POST /v1/accounts/me/email`, `…/confirm`).

### Deleting your account

As GitHub's "Delete your account": `DELETE /v1/accounts/me {confirm}` (sudo mode), `confirm`
being the person's handle, answers 204 and clears the session cookie.

- In one write, everything keyed by the person goes: sessions, sign-in links (GitHub, Google,
  SSO), the authenticator app and recovery codes, passkeys, pending codes and address changes,
  sign-in places and reset requests. The `users` row stays as a tombstone: the address becomes
  `<id>@deleted.invalid` (so the real one can be invited again, as a new account), the name is
  emptied, admin is dropped, and it's disabled for good (`disabled_by = 'self'`, `deleted_at`).
  Ids in the audit log still name it, and the handle stays taken, as their roll code owner keeps
  it.
- Every token the person made dies with it (a user's own token acts as its person now, and there's
  none), and their roll code owner is suspended as a disabled person's is: its tokens and machine
  links stop. Its repositories stay for an admin to decide on.
- Nothing brings it back: the People list leaves it out, and an admin's `PATCH /users/{id}` answers
  404.
- Refused for roll's last admin (409: make someone else an admin first) and for a company's people
  (403 `managed` for SCIM-provisioned ones, `sso_required` on an SSO-enforced domain): their
  admin removes them.
- The old address gets "Your roll account was deleted", in case it wasn't them.
- They leave every workspace project through the same path as a removal (docs/members.md): the
  audit log's `member.remove`, their tokens confined to a project revoked (D7), their shares,
  leases and shared folders ended, and their pending invites revoked (an audit row each). A project
  left with no owner who can sign in is the operator's or an admin's to give one. The deletion's
  write records it in an outbox (`account_deletions`), and other products' hooks
  (`Accounts::on_deleted`) run from it after the write, and again until each succeeds.
- It's an offboarding too ([Offboarding](#offboarding)), for what an admin reached outside their
  memberships and for sandboxes holding values they copied.

### Offboarding

Someone loses rights in roll when an admin disables them (`PATCH /users/{id} {disabled: true}`),
when SCIM deactivates them (`active: false` or `DELETE`), when an admin makes them no longer an
admin (`{admin: false}`), or when they delete their account. Their sessions end in that write, and
their tokens stop at their next use, but their memberships stay (a disabled person is still listed,
and an enabled one is back where they were). What was handed out on their say, and that nothing
checks again, ends at once rather than at its TTL, as Vault revokes a token's leases with it:

- **roll secrets** runs the member-removal hook (`Secrets::member_changed`) for every project
  holding an open share, a live lease, a shared folder or a key bound to hosts that they made
  (themselves, or a token or identity of theirs), and for their memberships' projects
  (`Secrets::person_offboarded`); never a project only others made things in. A disabled
  person's session grant sees nothing, so their dynamic database and cloud credentials are revoked
  (outside the write, as a removal's are), their one-time shares end and their shared folders stop
  being shared. A demoted admin keeps what their memberships still allow.
- **Agents sandboxes** whose copied secrets they gave (`secrets_by` is them, or a token of theirs)
  are stopped (`Code::stop_sandboxes_copied_by`). The next start or wake asks roll secrets again,
  and takes the values out.
- **The MCP gateway**: a disabled or deleted person's own sign-ins to upstream MCP servers end
  (`Gateway::person_offboarded`, audited as a `drop` by `offboarding`), and each authorization
  server is told their tokens are done with where it takes revocation (RFC 7009). A demoted admin
  keeps theirs.
- **Grants they sponsor** (docs/permissions.md, "Sponsors, suspending and access reviews"): every
  live token, machine client or connection no person owns that a disabled or deleted person sponsors
  is suspended (`Access::sponsor_offboarded`, why `sponsor_offboarded`, audited and alerted) until
  an admin names a new sponsor or resumes it. A demoted admin still answers for theirs.

The write records it in an outbox (`account_offboardings`, one row per person), and the hooks
(`Accounts::on_offboarded`, each named) run from it after the write, then every minute until each
succeeds. Disabling again records it again, and every hook runs again (a retry finishes what a
failure left). Enabling the account gives nothing back: revoked leases stay revoked, and the person
asks for new ones.

To end everything a person holds without disabling them, an admin cuts them off instead
(docs/permissions.md, "Cutting a person off"): their tokens, connections and machine clients are
revoked, their sessions end, and so do their sign-ins to the gateway's upstreams; their roll code
owner is cut off as disabling does (its tokens revoked, its agent machines' links closed). They can
sign in again.

On a fleet, a run claims one person at a time in a write and renews the claim every 20 seconds
while their hooks run, so a slow hook (a bulk deactivation's mail, an authorization server that
answers slowly) never lets another node take the person and run everything again. Each hook's
success is kept (`account_offboarding_hooks`) while the claim is held, and a person whose hook
failed is tried again once the claim lapses (a minute), running only the hooks that failed:

- **Exactly once** when nothing fails and no node stops mid-run: each hook, for each time the
  person loses rights.
- **At least once** otherwise: a node that dies or stalls for a minute after a hook succeeded and
  before that was kept leaves it to run again. Every hook is safe to run twice (a second run finds
  nothing left to end: no second event, suspension, mail or revocation).

## Routes

Bodies are JSON. Every error is `{"error": string}`, with a `code` where listed. Routes marked
**session** need a full session cookie (or, where it says so, the operator token); **csrf** means
the browser sends `X-Roll-CSRF` (every non-GET with a cookie does). **admin** means the operator
token or an admin's session.

### Shapes

```ts
type User = { id: string; email: string; handle: string; name: string; admin: boolean;
              disabled: boolean; created_at: number; totp: boolean; passkeys: number;
              identities: { provider: "github" | "google" | `sso:${string}`; login: string; email: string }[] };
type Session = { id: string; created_at: number; seen_at: number; expires_at: number;
                 user_agent: string; current: boolean };
type Invite = { id: string; email: string; admin: boolean; handle: string | null;
                created_by: string; created_at: number; expires_at: number;
                used_at: number | null; used_by: string | null; claims: boolean };
type SignedIn = { status: "signed_in"; user: User; session: Session; csrf: string };
type MfaRequired = { status: "mfa_required"; methods: ("totp" | "recovery")[]; csrf: string };
```

### Public

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/accounts` | | `{providers: {email: bool, github: bool, google: bool, sso: bool, passkey: bool}, beta: bool}`: which sign-ins are configured, and whether anyone can ask to join ("The beta"); to the operator and admins also `reseal: {key, resealed: "all" \| number \| null, unopened, finished_at}` ("Key rotation") |
| `GET /v1/accounts/session` | | `{status: "anonymous"}`, `MfaRequired` or `SignedIn` (always 200) |
| `POST /v1/accounts/invites/peek` | `{token}` | `{email, expires_at}`; 404 for a used, revoked, expired or unknown invite |
| `POST /v1/accounts/email/start` | `{email, invite?, return_to?}` | 202 `{challenge}` and `Set-Cookie` (the browser binding); 400 bad email; 403 `{code: "domain_not_allowed"}` outside the allowed domains, `{code: "sso_required"}` for a domain whose SSO connection enforces it; 503 `{code: "email_off"}` when mail isn't configured |
| `POST /v1/accounts/email/link` | `{link, confirm?}` | 200 `SignedIn & {return_to}` or `MfaRequired`, with `Set-Cookie`; 200 `{status: "confirm", email}` in a browser that didn't ask for the mail, until `confirm: true`; 400 `{code: "bad_link"}`; 403 `{code: "disabled"}` or `beta_requested` |
| `POST /v1/accounts/email/verify` | `{challenge, code}` | 200 `SignedIn` or `MfaRequired`, with `Set-Cookie`; 400 `{code: "bad_code"}` (wrong, used, expired or too many tries: one answer); 400 `{code: "invite_invalid"}`; 403 `{code: "disabled"}` or `beta_requested` (on the list, "The beta"); 409 `{code: "owner_held"}` or `owner_changed` (an invite that claims an owner, "Claiming an owner") |
| `POST /v1/accounts/agent/start` | `{email, user_code}` | 202 `{challenge}` whoever's address it is; 400 bad email or code; 403 `domain_not_allowed` or `sso_required`; 503 `email_off`. See "Signing up from an agent" |
| `POST /v1/accounts/agent/verify` | `{challenge, code}` | 200 `{status: "connected", handle}`, no session; 400 `bad_code`; 403 `beta_requested`; 409 `{code: "approve_in_browser"}`: the account is there, and the agent's link is the way in |
| `POST /v1/accounts/oauth/{provider}/start` | `{intent?: "signin" \| "link" \| "confirm", invite?, return_to?}` | `{url}` and `Set-Cookie` (the browser cookie); 400 `{code: "invite_invalid"}`; 404 provider not configured; `link` and `confirm` need a session (401) |
| `GET /v1/accounts/oauth/{provider}/callback` | query `code`, `state` (or `error`) | 303 to the dashboard, see above |
| `GET /v1/accounts/oauth/{provider}/visit` | query `r` (a product's request), `orgs=1`? | 303 to the provider, with the browser-binding cookie; see "Visitors" |
| `GET /v1/accounts/sso/visit` | query `r` (a product's request), `email`? | without `email` (or one no connection answers for): 200, a page asking for it; else 303 to the connection's provider, with the browser-binding cookie; see "Visitors" |
| `POST /v1/accounts/sso/start` | `{email, invite?, return_to?}`, or `{intent: "link"}` or `{intent: "confirm", return_to?}` with a session (csrf) | `{url}` and `Set-Cookie` (the browser cookie); 400 `{code: "no_sso"}` when no connection answers for the email's (verified) domain, `throttled`, `provider` |
| `GET /v1/accounts/sso/{id}/callback` | query `code`, `state` (or `error`) | 303 to the dashboard; `?error=` `unverified_email`, `domain`, `not_invited`, `link_required`, `linked_elsewhere`, `link_email`, `state` or `provider` |
| `POST /v1/accounts/signin/passkey/options` | | `{id, publicKey}` for `navigator.credentials.get`: with a session owing a second factor, that person's passkeys; without, any (throttled per address); 503 `{code: "passkeys_off"}` |
| `POST /v1/accounts/signin/passkey` | `{id, credential}` | 200 `SignedIn`, with `Set-Cookie`; 400 `{code: "passkey"}` (unknown, wrong site, unverified, copied, a used or another sign-in's challenge); 403 `{code: "sso_required"}` |
| `POST /v1/accounts/signin/reset-request` | `{reason}` (a session owing a second factor) | 202 `{id, state, created_at}`: admins are mailed; 401 without a first factor |
| `POST /v1/accounts/signout` | | 204, clears the cookie and deletes the session (any level; csrf) |

### Second factor (a session at level `mfa`, csrf)

| Route | Body | Answer |
| --- | --- | --- |
| `POST /v1/accounts/signin/totp` | `{code}` | `SignedIn` with a new cookie; 400 `{code: "bad_code"}`; 401 without an `mfa` session |
| `POST /v1/accounts/signin/recovery` | `{code}` | `SignedIn` with a new cookie (the code is used up); 400 `{code: "bad_code"}` |

### Your account (session, csrf)

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/accounts/me` | | `User` |
| `PATCH /v1/accounts/me` | `{name}` | `User` (1–100 characters) |
| `DELETE /v1/accounts/me` | `{confirm}` (your handle) | 204, signed out: the account is deleted (sudo mode; "Deleting your account"); 409 the last admin |
| `POST /v1/accounts/me/email` | `{email}` | 202 `{challenge}`: a code to the new address (sudo mode; "Your address") |
| `POST /v1/accounts/me/email/confirm` | `{challenge, code}` | `User` at the new address; 400 `{code: "bad_code"}`; 409 the address has an account now |
| `GET /v1/accounts/me/sessions` | | `Session[]`, newest first: `{id, created_at, seen_at, expires_at, user_agent, current, method, passkey}`; `method` is how it signed in (`email`, `github`, `google`, `sso`, `passkey`; `null` for sessions older than this), `passkey` whether a passkey was used in it (with `sso`, a phishing-resistant session) |
| `GET /v1/accounts/me/activity` | query `before?` (Unix ms), `limit?` (1–200, 50) | `{events: [{at, action, actor, ok, status, ip, user_agent, detail}]}`: your security log, newest first |
| `DELETE /v1/accounts/me/sessions` | | `{ended}`: every session of yours but this one ends ("Sign out of all other sessions"); tokens and app connections keep working, so the page points to Connections |
| `DELETE /v1/accounts/me/sessions/{id}` | | 204; 404 if it isn't yours |
| `DELETE /v1/accounts/me/identities/{provider}` | | 204; 404 if not linked |
| `POST /v1/accounts/me/totp` | | `{secret, otpauth_url, qr_png}` (`qr_png` a `data:image/png;base64,…` URL): a new seed, not on until confirmed; 409 if on; 503 `{code: "secret_key"}` without `ROLL_SECRET_KEY` |
| `POST /v1/accounts/me/totp/confirm` | `{code}` | `{recovery_codes: string[10]}`, shown once; 400 `{code: "bad_code"}`; 404 nothing to confirm |
| `DELETE /v1/accounts/me/totp` | `{code}` (TOTP or recovery) | 204; 400 `{code: "bad_code"}` |
| `POST /v1/accounts/me/recovery-codes` | `{code}` (TOTP) | `{recovery_codes}`, replacing the old ones |
| `POST /v1/accounts/me/export` | | your data as one JSON file (an attachment; sudo mode) |
| `GET /v1/accounts/me/reauth` | | `{fresh_until, methods: ("totp" \| "passkey" \| "email" \| "github" \| "google" \| "sso")[]}` (sudo mode) |
| `POST /v1/accounts/me/reauth` | `{code}`, `{challenge, code}` or `{id, credential}` | `{fresh_until}`; 400 `{code: "bad_code"}` or `{code: "passkey"}` |
| `POST /v1/accounts/me/reauth/email` | | 202 `{challenge}`: a code to the person's own address |
| `POST /v1/accounts/me/reauth/passkey/options` | | `{id, publicKey}`: the person's own passkeys |
| `GET /v1/accounts/me/passkeys` | | `{passkeys: [{id, name, created_at, last_used_at, synced}]}` (never a key) |
| `POST /v1/accounts/me/passkeys/options` | | `{id, publicKey}` for `navigator.credentials.create`; 409 at 20 passkeys |
| `POST /v1/accounts/me/passkeys` | `{id, name, credential}` | 201 `Passkey`; 400 `{code: "passkey"}`; 409 already registered |
| `PATCH /v1/accounts/me/passkeys/{id}` | `{name}` | `Passkey` (1–64 characters) |
| `DELETE /v1/accounts/me/passkeys/{id}` | | 204; 404 if it isn't yours |

Linking: `POST /v1/accounts/oauth/{provider}/start {intent: "link"}` with the session, then the
same callback; on success it redirects to `return_to` (default `/dashboard/account`).

### Admin (operator token or an admin's session)

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/accounts/passkey-policy` | | `{require, models: [{aaguid, name, roots}]}` (hardware keys only) |
| `PUT /v1/accounts/passkey-policy` | `{require, models}` | the policy, checked (UUIDs, names, PEM roots; a model when required); sudo mode; 400 `{code: "policy"}` |
| `GET /v1/accounts/policy` | | `{require_second_factor, idle_minutes?, max_session_hours?, phishing_resistant?}` |
| `PUT /v1/accounts/policy` | `{require_second_factor, idle_minutes?, max_session_hours?, phishing_resistant?: "admins" \| "everyone"}` | the policy (sudo mode; the whole of it); 400 `policy`; 409 turning on phishing-resistant sign-in from a session that hasn't used a passkey |
| `GET /v1/accounts/domain-policy` | | `{domains, open, beta?}` (who can sign in) |
| `PUT /v1/accounts/domain-policy` | `{domains, open?, beta?}` | the policy, domains normalised (the whole of it: `beta` left out turns it off); sudo mode; 400 `domains` or `lockout` |
| `GET /v1/accounts/beta` | | `BetaRequest[]`: `{id, email, name, login, via, asked_at, state, decided_by, decided_at}`, waiting first (oldest first), then `approved`, then `declined`; 500 at most |
| `POST /v1/accounts/beta/{id}/approve` | | `BetaRequest`: let in, and mailed the first time |
| `POST /v1/accounts/beta/{id}/decline` | | `BetaRequest`: declined, not mailed |
| `DELETE /v1/accounts/beta/{id}` | | 204: forgotten; they can ask again |
| `GET /v1/accounts/network-policy` | | `{on, networks}` (allowed networks) |
| `PUT /v1/accounts/network-policy` | `{on, networks}` | the policy, networks normalised; sudo mode; 400 `networks` or `lockout` |
| `GET /v1/accounts/reset-requests` | | `ResetRequest[]`: `{id, user, email, handle, reason, ip, user_agent, created_at, state, decided_by, decided_at}`, pending first |
| `POST /v1/accounts/reset-requests/{id}/approve` | | `ResetRequest`: TOTP and recovery codes gone (sudo mode; 403 `own_request` for your own; 409 decided) |
| `POST /v1/accounts/reset-requests/{id}/deny` | | `ResetRequest` (sudo mode) |
| `POST /v1/accounts/invites` | `{email, admin?, handle?}` | 201 `Invite & {token, url}` (the token is shown once, and mailed when mail is on; `claims` when `handle` names a person's roll code owner no account holds, "Claiming an owner": sudo mode, as `admin` is); 403 `{code: "domain_not_allowed"}`; 409 an account has the email, or `{code}` `owner_org`, `owner_held`, `owner_suspended` |
| `GET /v1/accounts/invites` | | `Invite[]`, newest first |
| `DELETE /v1/accounts/invites/{id}` | | 204 (unused invites only; 409 once used) |
| `POST /v1/accounts/invites/{id}/resend` | | `Invite` with a fresh `token` and `url`, valid another 7 days, mailed again; the old link stops at once, and so do sign-ins already begun with it (sudo mode for an invite that makes an admin); 409 used, or the address has an account now |
| `GET /v1/accounts/users` | | `User[]`, oldest first; each with `last_active_at` (a sign-in or a session's use, noted every five minutes; `null` if not since roll began keeping it). People (exported as CSV from the page: handle, name, address, admin, turned off, second factors, dormant, last active, made; cells defused as the audit export's are) marks anyone with none in 90 days as dormant, as GitHub Enterprise's dormant users report does: turning off accounts nobody uses closes a way in |
| `PATCH /v1/accounts/users/{id}` | `{admin?, disabled?}` | `User`; disabling deletes the user's sessions and cuts off their roll code owner (its tokens are revoked and its machines' links closed; turning the account back on gives none of them back); disabling or dropping `admin` offboards them ([Offboarding](#offboarding)) |
| `DELETE /v1/accounts/users/{id}/sessions` | | 204: signs the user out everywhere (sessions only: their tokens, connections, roll code tokens and agent machines keep working; `POST /v1/access/people/{id}/revoke` ends those too, docs/permissions.md "Cutting a person off") |
| `GET /v1/accounts/users/{id}/sessions` | | `Session[]`: the person's sessions (none `current`) |
| `DELETE /v1/accounts/users/{id}/sessions/{session}` | | 204: ends that one session (a lost laptop); 404 if it isn't theirs |
| `GET /v1/accounts/users/{id}/activity` | query `before?`, `limit?` | `{events}`: the person's security log, the same events they see of themselves (Okta's per-user System Log); "Security log" on a person in People |
| `GET /v1/accounts/sso` | | `SsoConnection[]` (`{id, name, issuer, client_id, domains, verified, enforce, provision, created_at, redirect_uri, dns: {name, value}, scim, groups, ema}`; never the secret) |
| `POST /v1/accounts/sso` | `{name?, issuer, client_id, client_secret, domains, enforce?, provision?, ema?}` | 201 `SsoConnection`; 400 when the issuer's discovery doesn't answer, `public_domain`; 409 a domain has a connection already; 503 `{code: "secret_key"}` without `ROLL_SECRET_KEY` |
| `POST /v1/accounts/sso/{id}/verify` | | `SsoConnection`: its claimed domains whose `_roll-sso.<domain>` TXT record has its value are verified |
| `PATCH /v1/accounts/sso/{id}` | `{name?, client_id?, client_secret?, domains?, enforce?, provision?, session_hours?, groups?, ema?}` | `SsoConnection` (`ema` off drops what its sessions kept for it) |
| `DELETE /v1/accounts/sso/{id}` | | 204: its people's links go; their accounts stay; its SCIM token stops |
| `POST /v1/accounts/sso/{id}/scim` | | 201 `{token, base_url}`: its SCIM token, shown once (replacing the old one) |
| `DELETE /v1/accounts/sso/{id}/scim` | | 204: SCIM off (the token stops at once) |

A non-admin session on these is 403 `{code: "admin_only"}`; no credentials at all is 401.

## Audit

People's accounts are in roll's audit log (`/dashboard/access/audit`, `GET /v1/access/audit?product=accounts`,
and the SIEM sinks), as Okta's System Log and GitHub's audit log keep them:

- every write to an accounts route, once answered: its method and route (`PATCH
  /v1/accounts/users/{id}`), the id it names, who made it (a person's id, `operator`,
  `anonymous`), its status, the client's address (read as the gate reads it: trusted proxies) and
  user agent: invites, users disabled or made admin, sessions ended, SSO connections and SCIM
  tokens, TOTP, links;
- every sign-in that ended, well or not (`sign_in`): the person (or `anonymous`), the method
  (`email`, `github`, `google`, `sso:<connection>`, `totp`, `recovery_code`) and why it was refused
  (`bad_code`, `sso_required`, `disabled`, `not_invited`…);
- SCIM's changes (`scim.create`, `scim.update` with `active`; `scim.group.create`, `.update` and
  `.delete` with the members added, removed and skipped), as `scim:<connection>`.

Never a body: no code, token, secret or password is in an event. Starting a sign-in isn't
recorded (its end is).

The sign-in report, as Okta's and Google Workspace's: an admin's account page links the People
section to the audit log narrowed to accounts (`/dashboard/access/audit?product=accounts`),
which downloads as CSV for a spreadsheet or JSON lines for a log tool. An admin's session reads
it as the operator does (an admin carries `Operator`); its downloads send the session like every
other call (`withSession`: `lib/session-fetch.test.ts` fails on a fetch to rolld without it).

The audit log names people by handle as well as id (`actor_handle`, `resource_handle`; the CSV's
last two columns), disabled and deleted people too, so filtered to accounts it reads as Okta's
and Google Workspace's sign-in reports do.

Each person reads their own (`GET /v1/accounts/me/activity`, "Recent activity" on the account
page, as GitHub's security log): their sign-ins, refused ones too, with the method, address and
device, and every change to their account, whoever made it (them, an admin, SCIM). An event is
theirs when it's about them: its resource is their id (a person's own routes, `/v1/accounts/me…`,
are about them). A wrong email code for their account is theirs too (refused, by `anonymous`: whoever
tried isn't known), so someone guessing at their sign-in shows up there; a sign-up's code, which no
account has yet, is the operator's log only.

## Mail

- A mail is plain text; the ones with something to press or type (the sign-in link, an invite, the
  code that confirms it's you) carry the same thing as HTML too (`mail::page`): a banner, a heading,
  one button, the code. It has a dark theme for the programs that follow the reader's. The banner
  is roll's bots in front of Horizon with the logo over them, a PNG the dashboard serves
  (`<web>/brand/mail-crew.png`), since mail programs draw neither SVG nor a canvas; one that holds
  images back shows "roll" there. The picture is
  `apps/dashboard/scripts/marketing-shots/mail-banner.tsx`; `mail-banner.mjs` beside it makes the PNG.
- Every mail ends with the company's details (`COMPANY` in `src/mail.rs`), which UK law asks for on
  a company's letters and mails; the HTML ones link the terms and the privacy policy beside them.
  The dashboard's copy is `apps/dashboard/src/lib/company.ts`: change both together.
- `ROLL_ACCOUNTS_MAIL_FROM` (e.g. `roll <noreply@roll.sh>`) turns on mail through SES v2
  (`ses:SendEmail`; the SDK's default credentials and `AWS_REGION`).
- `ROLL_ACCOUNTS_OUTBOX=<dir>` writes each mail to `<dir>/<ms>-<id>.json`
  (`{to, subject, text}`) instead: local development and tests only. It's never on unless set.
- Without either, email sign-in is off (`/email/start` is 503) and invites return their link
  for the operator to pass on (the person can also sign in with GitHub or Google at that
  address).
- `POST /email/start` answers as soon as the address is valid. Everything that depends on whether
  the address has an account (lookups, the throttle, hashing the code, storing it, the mail) runs
  after that, off the request, so the answer's timing doesn't say.

## Settings

| env | |
| --- | --- |
| `ROLL_ACCOUNTS_MAIL_FROM`, `ROLL_ACCOUNTS_OUTBOX` | see "Mail" |
| `ROLL_ACCOUNTS_GITHUB_CLIENT_ID`, `ROLL_ACCOUNTS_GITHUB_CLIENT_SECRET` | a GitHub OAuth app; callback `<api>/v1/accounts/oauth/github/callback` |
| `ROLL_ACCOUNTS_GOOGLE_CLIENT_ID`, `ROLL_ACCOUNTS_GOOGLE_CLIENT_SECRET` | a Google OAuth client (web); callback `<api>/v1/accounts/oauth/google/callback` |
| `ROLL_SECRET_KEY` | seals TOTP seeds and SSO client secrets; TOTP and SSO are off without it. rolld hands accounts the deployment key, so the same key wrapped by a key service or given by a sealed start works too, and a rotation's previous and next keys open what the old key sealed until it's sealed again with the new one ("Key rotation" above; docs/secrets.md, "Encryption" and "Key rotation") |
| `ROLL_ACCOUNTS_SSO_ALLOW_PRIVATE` | `1`: SSO providers on private addresses and plain http (local development and tests only) |
| `ROLL_ACCOUNTS_DOH` | the DNS-over-HTTPS endpoint (`application/dns-json`) SSO domains' TXT records are read from (default Cloudflare's) |
| `ROLL_CODE_PUBLIC_URL`, `ROLL_WEB_URL` | the API's and the dashboard's public URLs (the edge sets `https://api.<domain>` and `https://<domain>`). `ROLL_WEB_URL` unset with `ROLL_DASHBOARD_ORIGIN` set is that list's first origin (never a request's Host), and rolld logs the one in effect at start: invites, sign-in mails, passkeys and OAuth's metadata name it |
| `ROLL_DASHBOARD_ORIGIN` | the origins CORS and the CSRF check accept |

A provider is on when both its id and secret are set.

## Phase 2: per-user separation of the other products

Each product needs its resources to have an owner, and its routes to scope by the signed-in user:

- **Postgres** (`pg-control`): an owner on projects; list and every `/v1/projects/{id}`,
  `/v1/endpoints` route checks it; connection strings stay per project.
- **Redis** (`redis-control`): an owner on databases; same for `/v1/redis`.
- **Storage**: already has accounts and IAM (`s3-store/src/accounts.rs`): map a user to a storage
  account (created on first use) and sign the dashboard's requests as that account's console
  session, through the one evaluator.
- **Streams**: SASL tenancy already scopes the data plane; give each user a tenant and scope the
  control plane's `/v1/streams` to it.
- **Tasks**: hosted tenants exist (`/t/{tenant}`); give each user a tenant and route the
  dashboard to it.
- **Queues**: a vhost per user, and scope `/v1/queues` by vhost.
- **NoSQL**: an owner on databases; scope `/v1/nosql`.
- **Search**: done. A cluster's `owner` is the person who made it (none for the operator's and
  admins'; a branch keeps its parent's); `/v1/search` is a `User` route that lists a person's own
  clusters and answers 404 for another's; workspace `Owners` answers for `search` from it
  (docs/search/README.md, "Who reaches it").
- **Workspace**: done in phase 1.
- **Billing** (Home's spend): per user once the above carry owners.
- **Orgs**: users in roll code orgs, and invites into an org.
- **Passkeys**: done (see "Passkeys").
- **Handles**: renaming a handle renames the roll code owner.
- **CLI**: `roll login` through the device flow, giving a session-backed token.
