# roll secrets

roll secrets stores the secrets and environment variables of a workspace project
(docs/workspace.md). A project has environments (`development`, `staging`, `production` and any the
team adds), each environment has folders, and each folder has secrets. Every write is versioned, an
environment can be rolled back to any point in time, values can reference other values, and a secret
can be **linked** to a roll resource in the project (a Postgres branch, a Redis database, a bucket,
a stream, a search cluster…) so it stays correct when that resource changes or rotates.

Infisical is the reference for depth (projects, environments, folders, references, imports,
versions, point-in-time recovery, personal overrides, rotation, dynamic secrets, approvals, audit,
`infisical run`). roll does better where it hosts the resources itself: links instead of pasted
connection strings, rotation and short-lived credentials issued by the product, and preview
environments that inherit from a base environment instead of copying it.

## Start here

This file is roll secrets' reference and design: the concepts, every feature's rules, the HTTP API,
its tables and its metrics. To get something done, start with a guide:

- [Getting started](secrets/getting-started.md): install the CLI on Linux, macOS or Windows, log
  in, set up a first project, run a command with its values, and find your way in the dashboard.
- [Moving from another manager](secrets/moving-from.md): Doppler, Infisical, Vault and OpenBao, AWS
  Secrets Manager, 1Password, and `.env` files.
- [Platforms](secrets/platforms.md): CI (GitHub Actions, GitLab, Azure Pipelines), Kubernetes (the
  operator, the CSI provider, External Secrets Operator), VMs (EC2, Compute Engine, Azure, bare
  metal), Windows, AWS Lambda, and local development.

The guides show the steps and link here for the rules.

- Code: `crates/roll-secrets` (store, crypto, references, router), mounted by
  `crates/rolld/src/secrets.rs`, which also implements the link providers; the sync kinds are
  `crates/rolld/src/secrets/syncs.rs`.
- Client: `apps/dashboard/src/lib/secrets-api.ts`. Change it and this contract together.
- CLI: `roll secrets …` and `roll run` in `crates/roll-cli/src/secrets.rs`.
- Tests: `crates/roll-secrets/tests/api.rs` (the router in process, on SQLite or Postgres),
  `crates/roll-secrets/tests/nodes.rs` (two stores racing on one database),
  `crates/roll-cli/tests/secrets.rs` (`roll run`, with `--watch`, and `roll secrets agent` against
  roll secrets in process),
  `crates/rolld/tests/secrets.rs` (each product's link against the real rolld, and a sealed start),
  `apps/dashboard/src/lib/secrets-*.test.ts`. `pnpm test:secrets` runs them (`--docker`: on
  Postgres, and the Postgres link).

## Clients

A service reads its environment from code with `@roll/secrets` (`packages/secrets`) and the same
token `roll run` uses (a roll token, or a workload identity's login). `resolveSealed` has the
values sealed to a key only that process holds (`resolve` with `sealTo`, then `open`, for an answer
carried elsewhere), and `watch` follows the digest and renews dynamic credentials' leases, as `roll
run --watch` does:

```ts
import { createClient, generateKeyPair, loginWithIdentity } from "@roll/secrets";

const secrets = createClient({ api: process.env.ROLL_API_URL!, token: process.env.ROLL_TOKEN! });
const { values } = await secrets.values("staging");
const keys = generateKeyPair(); // generateKeyPair({ p256: true }) for a FIPS build of rolld ("Sealed boxes")
const { values: env } = await secrets.resolveSealed("staging", { consumer: "app:web", secretKey: keys.secretKey, p256: keys.p256 });
const stop = secrets.watch("staging", { onChange: (v) => reconfigure(v.values) });

// A process that reads values per request keeps them a while: within the TTL from memory,
// then a conditional read that costs a 304 (nothing read, issued or audited) while unchanged.
const cached = createClient({ api: process.env.ROLL_API_URL!, token: process.env.ROLL_TOKEN!, cacheTtlMs: 30_000 });

// A reader that can't renew a lease (a playbook, a one-off script): no dynamic credential is
// issued, those keys are left out and named in `dynamic`, and the answer can be kept.
const { values: plain, dynamic } = await secrets.values("staging", { dynamic: false });

// The values as text, as `roll secrets export` writes them: dotenv, shell, json, yaml, docker or
// kubernetes. Never kept by `cacheTtlMs`.
const dotenv = await secrets.export("staging", "dotenv", { path: "/api" });

// One key's writes (`PUT`/`DELETE …/secrets/{key}`). A set replaces a link the key had; a
// delete of a key that isn't there is `{deleted: false}`. A protected environment, or a folder
// that needs approval, throws `SecretsError` with the code `approval_required` (open a change
// request instead). Errors never hold the value, and both drop the client's cached reads.
await secrets.set("staging", "FEATURE_FLAGS", "beta", { path: "/api", comment: "rollout" });
const { deleted } = await secrets.delete("staging", "OLD_KEY", { path: "/api" });

// One key's reads, for a tool that writes only what differs (a playbook's check mode). `secret`
// is the key's record without its value (`GET …/secrets/{key}`: `version`, `comment`, the
// link's `link_kind` only, and `source`: own, base or import), null when the folder has no such
// key. `storedValue` is the value as stored, references unresolved (`…/value?resolve=false`):
// a reveal, audited and never cached, and no error holds it.
const record = await secrets.secret("staging", "FEATURE_FLAGS", { path: "/api" });
const stored = await secrets.storedValue("staging", "FEATURE_FLAGS", { path: "/api" });

// A workload identity's login with the workload's own OIDC token: `tokenSource` is called for a
// fresh one at each login (the first, then before the roll token ends and when it's refused).
const ci = await loginWithIdentity({ api: process.env.ROLL_API_URL!, identity: "idn_…", tokenSource: () => readFile(tokenFile, "utf8") });

// An encryption key (below, "Encryption keys"): the key stays in roll.
const cards = secrets.transit("cards");
const ct = await cards.encrypt(cardNumber, `order:${id}`);
const index = await cards.hmac(email); // a lookup column over encrypted emails
```

All six runtime clients (TypeScript, Go, Python, Java, .NET and Ruby) have this surface, and
behave alike in these places:

- **A sealed resolve opens only as what was asked.** The client asks for `seal_version` 2 and
  builds the box's associated data (`roll-secrets:v2:<project>:<env>:<folder>:<consumer>`, below
  in "Over HTTP") from the project, environment, folder and consumer it asked for, never from the
  `context` the answer carries, and refuses an answer sealed for anything else with the code
  `sealed_context`. Something between the two that holds a box sealed to the same key for staging,
  for another folder or for another consumer can't pass it off as what was asked. A box's `v` is
  compared whole: `4294967297` isn't version 1.
- **A P-256 key when asked.** Each makes the key a sealed resolve is sealed to as X25519
  (`roll-seal-v1`), or as P-256 (`roll-seal-v2-p256`, which a FIPS build of rolld needs) through
  its `p256` option, and opens both boxes, each only with a key of its own curve ("Sealed boxes").
  A P-256 key from saved bytes: TypeScript takes the scalar with `{ p256: true }`, Go
  `ecdh.P256().NewPrivateKey`, Python `ec.derive_private_key`, Ruby `Seal.private_key(raw, p256:
  true)`; Java's and .NET's `SealKey.fromP256`/`FromP256` take the public key beside the scalar,
  since the JDK can't derive one from the other, and check that the two agree.
- **A watch waits after a read that fails.** The digest still differs from what the watch holds,
  so asking at once would loop as fast as the round trip allows (a token that lost `reveal`, or a
  429, from every running app). It waits 1 s, doubling with each failure in a row, with jitter,
  never more than its interval; at least a 429's `Retry-After` (at most an hour); and the whole
  interval after a 401 or 403, since asking again soon won't change it. It never stops by itself:
  each failure goes to its error callback (each client's error carries a 429's `retryAfter`), and a
  token given `reveal` back recovers without a restart. A change that doesn't resolve (a link
  down for a moment while a rotator rotates it) is such a failure: the running values stay, and
  it's read again after the same backoff until it resolves, whether or not the digest moves again
  (it may not when the link recovers), as `roll run --watch` does. When the first values' callback throws,
  nothing is running yet, so the next round delivers the same values again; after that, a callback
  that throws waits for the next change. Closing Java's watch (and so a Spring
  context with `roll.secrets.refresh`) starts no request once it has begun, cancels the one in
  flight, and waits (5 s at most) for the watch's thread to end.
- **No client follows a redirect.** roll never answers one, and a followed 307 or 308 sends the
  request's body again wherever it points: a login's OIDC token or credentials, to any host. Every
  call to roll goes out with redirects off, whatever client the caller handed in, and the caller's
  own is never changed: Go's `HTTP` and Java's `httpClient` are copied with redirects off (Java's
  only when it follows them), TypeScript's `fetch` is called with `redirect: "manual"`, and
  Python's http.client, Ruby's Net::HTTP and .NET's own `HttpClient` follow none. A 301, 302, 303, 307
  or 308 is the client's error with the code `redirect`, naming the status and nothing of the
  body (a browser's opaque redirect is status 0): set the API's URL to where it points. .NET takes
  a caller's handler (`RollSecretsOptions.Handler`: a proxy, client certificates, a delegating
  handler) and turns redirects off on the `SocketsHttpHandler` or `HttpClientHandler` at the end
  of its chain, refusing one that has already sent a request. It can't change an `HttpClient` from
  outside, so one passed in `RollSecretsOptions.HttpClient` instead must be built on a handler with
  `AllowAutoRedirect = false`; an answer that one followed a redirect for is the same error (status
  0), never read, but the request went there (without `Authorization`, which .NET drops on every
  redirect). Calls to other services keep their own behaviour: GitHub
  Actions' OIDC token (every client), and Python's AWS calls (STS, the container and instance
  credentials endpoints). No client cuts an answer short: the Go, Python, Java, .NET and Ruby
  clients fail on one over 16 MiB. The `roll` CLI follows none either: every HTTP client it builds
  comes from one constructor (`roll-cli/src/main.rs`, `http`; a unit test fails on any other), and
  a 301, 302, 303, 307 or 308 from the API (or a proxy or ingress in front of it) is an error with
  the code `redirect` naming the status and where it pointed, so a `roll secrets set` never sends
  its value again, and a workload login never its OIDC token, wherever a redirect points.

  **Upgrading:** an API URL that answered with a redirect (a proxy sending `http://` to
  `https://`, an old host name, a trailing slash) fails at its first request with the code
  `redirect` instead of following it: set the URL to where it pointed.
- **Plain http:// stays on this machine.** An API that's `http://` to anything but loopback
  (`localhost`, `127.0.0.0/8`, `::1`) is refused (400 `config`), since the token would cross the
  network in the clear, unless the caller opts in: `insecureHttp`, `insecure_http`,
  `InsecureHTTP`, `insecureHttp(true)`, `InsecureHttp`, or `ROLL_INSECURE_HTTP=1` in the
  environment (`roll`'s `--insecure-http`, the same variable). The CSI provider's `-allow-http`
  sets it; sandboxes get it with a plain-http API the operator configured.

  **Upgrading:** anything pointed at a plain `http://` roll API on another machine (an in-cluster
  `http://rolld.roll.svc:7070`, a LAN address) stops at its first request until it opts in. Per
  component:

  | Component | Opt-in |
  | --- | --- |
  | `roll` (the CLI, `roll run`, `roll agent up`) | `--insecure-http`, or `ROLL_INSECURE_HTTP=1` |
  | TypeScript (`@roll/secrets`) | `insecureHttp: true`, or `ROLL_INSECURE_HTTP=1` |
  | Go (`sdk/go/secrets`) | `Client.InsecureHTTP` (a login's: `secrets.LoginInsecureHTTP()`), or `ROLL_INSECURE_HTTP=1` |
  | Python (`roll_secrets`) | `insecure_http=True` (`Client`, `login_with_identity`), or `ROLL_INSECURE_HTTP=1` |
  | Java | `Builder.insecureHttp(true)`, or `ROLL_INSECURE_HTTP=1` |
  | .NET | `RollSecretsOptions.InsecureHttp`, or `ROLL_INSECURE_HTTP=1` |
  | Ruby | `insecure_http: true`, or `ROLL_INSECURE_HTTP=1` |
  | Kubernetes operator | the chart's `roll.insecureHttp=true`, or `ROLL_INSECURE_HTTP=1` in `deploy/operator.yaml` |
  | Secrets Store CSI provider | `-allow-http` (as before), which sets it |
  | AWS Lambda extension | `ROLL_INSECURE_HTTP=1` on the function |
| GitHub Action (`sdk/github-action`) | `insecure-http: true`, or `ROLL_INSECURE_HTTP=1` in the step's `env` |
  | Terraform provider | `insecure_http = true`, or `ROLL_INSECURE_HTTP=1` |
  | Ansible (`roll.secrets`) | `insecure_http: true` on the lookup or the module, or `ROLL_INSECURE_HTTP=1` |
  | Sandboxes (roll code) | set by roll when the operator's API URL is `http://` |

  `https://` and loopback (`localhost`, `127.0.0.0/8`, `::1`) need nothing.
- **No answer is the client's own error, and a read is tried again.** A network failure or a
  timeout is the client's error type (`SecretsError`, `*secrets.Error`, `RollSecretsException`)
  with status 0 and the code `io` or `timeout`, the transport's error as its cause, named by its
  kind only (never the URL's token or a value), so `except SecretsError: use_cached()` holds in an
  outage. A read (a GET) that got no answer or a 5xx is tried again `retries` times (2 by default,
  0 for none; Go's `Retries`: 0 is the default, negative none) after 250 ms and then 500 ms, with
  jitter; never a write, and never a 4xx. A body that stops short of its length (the connection
  cut) is no answer too (`io`, and a read is tried again), and one over 16 MiB fails. A 2xx whose
  body doesn't parse (a proxy's page) is the client's error too, status 0 and the code `invalid`,
  with no cause: a JSON parser's error can quote the body (Ruby's message, Python's `.doc`, V8's
  `SyntaxError`, a byte or a number in Go's), so it's dropped, never wrapped. Every request has a
  timeout, a long poll's wait on top: TypeScript's `timeoutMs` (30 s; 0 for none), Python's and
  Ruby's `timeout` (30 s), Java's and .NET's 30 s, Go's `HTTP` client's (60 s by default). A
  login's options in Go (`secrets.LoginHTTP(h)`, `secrets.LoginInsecureHTTP()`) apply to the login
  and every renewal.
- **Connections are kept.** TypeScript's `fetch` and the Go, Java and .NET clients keep
  connections to roll open between requests; Python (http.client) and Ruby (Net::HTTP) keep one
  per client and thread, reopened after an error or once the server closed it, through the proxy
  the environment names (`HTTPS_PROXY`, `NO_PROXY`), so a watch's long polls and a service's reads
  pay one TLS handshake, not one each. Against a fake rolld on loopback (300 reads in a row):
  Python 0.92 → 0.43 ms a read in plain http and 3.7 → 0.49 ms over TLS; Ruby 1.4 → 0.24 ms and
  6.8 → 0.31 ms.
- **Leases.** `renew` (`Renew`, `RenewAsync`) pushes a dynamic credential's lease out; `revoke`
  (`Revoke`, `RevokeAsync`) ends it now (`DELETE …/leases/{id}`), for a consumer that's done with
  it before its TTL. A `Values` says when each lease ends (`lease_ends`, Go's `LeaseEnds`, Java's
  `leaseEnds()`, .NET's `LeaseEnds`), and a watch renews each at two thirds of the life it has
  left, revoking what it no longer hands out when asked (`revokeOnStop`): ["Renewing
  leases"](#renewing-leases). The Lambda extension revokes its sandbox's leases at SHUTDOWN.
- **Printed, a `Values` names its keys only.** Go's `String`/`GoString`/`Format`/`LogValue`,
  Python's `__repr__`, Java's `toString`, .NET's `ToString`, Ruby's `inspect`, and TypeScript's
  `toString`, `toJSON` and `util.inspect` say `Values{keys: […], problems: n, leases: n}`, so a
  logged or stringified answer never carries a value; the values are read through `values`.


- **Go:** `Values(…, secrets.WithoutDynamic(), secrets.Unresolved())`, `Export`, `Set`, `Delete`,
  `Secret` (a `*SecretInfo`, nil when missing), `StoredValue` and
  `secrets.LoginWithIdentity(ctx, api, identity, tokenSource)`.
- **Python:** `values(…, dynamic=False, resolve=False)`, `export`, `set`, `delete`, `secret` (a
  `SecretInfo`, None when missing), `stored_value` and
  `roll_secrets.login_with_identity(api, identity, token_source)`.
- **Java:** `values(env, path, dynamic, resolve)`, `export`, `set`, `delete`, `secret` (null when
  missing), `storedValue`, and a workload login through the builder (`identity`, `oidcToken`).
- **.NET:** `ValuesAsync(env, new ValuesOptions { Dynamic = false, Resolve = false })`,
  `ExportAsync`, `SetAsync`, `DeleteAsync`, `SecretAsync` (null when missing), `StoredValueAsync`
  and `RollSecretsClient.LoginWithIdentityAsync(api, identity, tokenSource)`.
- **Ruby:** `values(env, dynamic: false, resolve: false)`, `export`, `set`, `delete`, `secret` (nil
  when missing), `stored_value` and `RollSecrets.login_with_identity(api, identity, token_source)`.

Each exports the OIDC token source its `fromEnv`/`FromEnv`/`from_env` (or builder) uses
(`oidcTokenFromEnv`, `OIDCTokenFromEnv`, `oidc_token_from_env`, Java's
`RollSecrets.oidcTokenFromEnv`, .NET's `Oidc.TokenFromEnvAsync`): `ROLL_OIDC_TOKEN`, the file
`ROLL_OIDC_TOKEN_FILE` names, or GitHub Actions' token for `ROLL_OIDC_AUDIENCE` (the API's URL by
default). In TypeScript,
`await fromEnv()` reads `ROLL_API_URL`, `ROLL_TOKEN` or `ROLL_IDENTITY`, and `ROLL_PROJECT`.

In Go, `sdk/go/secrets` has the same surface, and `FromEnv` logs a workload identity in with
its own OIDC token as `roll run` does (`ROLL_IDENTITY`). It logs in again before the login's
token ends, and when the server refuses it, reading the OIDC token afresh each time, so a
long-running watch keeps working:

```go
c, err := secrets.FromEnv(ctx)
err = c.Watch(ctx, "staging", secrets.Watch{OnChange: func(v *secrets.Values) error { return reload(v.Values) }})
```

In Python, `sdk/python/roll_secrets` (`roll-secrets`, the standard library but for sealed
resolves, which need the `seal` extra):

```python
c = roll_secrets.from_env()
c.watch("staging", lambda v: reload(v.values))
```

In Java, `sdk/java/secrets` (`sh.roll:roll-secrets`, Java 17 and the JDK only):

```java
RollSecrets c = RollSecrets.builder().build(); // ROLL_API_URL, ROLL_TOKEN or ROLL_IDENTITY, ROLL_PROJECT
Watch w = c.watch("staging", WatchOptions.of(v -> reload(v.values())));
```

A Spring Boot app imports a folder into its `Environment` with `sdk/java/secrets-spring`
(`sh.roll:roll-secrets-spring`, Spring Boot 3): `spring.config.import=roll-secrets:production/api`
in `application.properties` (`optional:roll-secrets:…` starts without it when roll can't answer
or refuses), the `roll.secrets.*` settings or the variables above, dynamic keys left out unless
`roll.secrets.include-dynamic`, and with `roll.secrets.refresh=true` the watch swaps new values
in and publishes a `RollSecretsRefreshedEvent`.

In .NET, `sdk/dotnet/secrets` (`Roll.Secrets`, .NET 8 and the base class library only, X25519
its own), with `AddRollSecrets` for `IConfiguration` in `Roll.Secrets.Configuration`:

```csharp
using var c = new RollSecretsClient(); // ROLL_API_URL, ROLL_TOKEN or ROLL_IDENTITY, ROLL_PROJECT
await using var w = c.Watch("staging", new WatchOptions { OnChange = v => Reload(v.Values) });
builder.Configuration.AddRollSecrets("staging", s => s.ReloadOnChange = true);
var ct = await c.Transit("cards").EncryptAsync(cardNumber, $"order:{id}");
```

In Ruby, `sdk/ruby/roll_secrets` (`roll_secrets`, the standard library only, sealed resolves
included; its README loads values into a Rails app at boot):

```ruby
c = RollSecrets.from_env
c.watch("staging") { |v| reload(v.values) }
```

### Renewing leases

A dynamic credential lives as long as its lease (`ttl_minutes`: 15 minutes to 7 days; below,
"Links"). Every answer that issues one says when each lease ends: `lease_ends` maps each of
`leases` to its end (Unix ms, the lease list's `expires_at`), in a values read, a resolve (its
sealed form too, in the clear beside the box: an id and a time, never a value) and a watcher's
delta read. A renewal's answer (`Lease`) says the new end. Vault answers `lease_duration` the
same way, and Vault Agent renews at two thirds of it.

Everything of roll's that renews (`roll run --watch`, `roll secrets render --watch`, `roll secrets
agent`, the six clients' watches) follows one schedule:

- **Two thirds of the life left.** A lease is renewed once two thirds of the life it had left when
  its end was said have passed (at least a second later): a 60-minute lease at 40 minutes, a
  15-minute one at 10. Its renewal's answer says the new end, and the next renewal is two thirds
  of the way to that.
- **A failed renewal is tried again before the lease ends.** One that got no answer, a 429 or a
  5xx is tried again after 1 s, doubling up to a minute, with jitter (between half and all of it),
  at least a 429's `Retry-After`, and never later than half the life the lease has left: a
  15-minute lease whose renewal fails at 10 minutes is tried about ten times before it ends, not
  once 10 minutes later. A 403 (the caller may no longer renew it) or a 404 won't change by
  asking again, so the lease ends when it's due and the next change's read issues a new one. A
  watch's error callback sees each failure; `roll run` names the lease and when it ends.
- **A lease that can't be renewed is replaced.** A 400 (GitHub App tokens, Google and Azure access
  tokens and AWS sessions don't renew: "resolve again for a new one") or a 409 (the lease ended,
  would outlive its 30 days, or its resource left the project) has the watch read its folder again
  at once, whatever the digest says, as Vault Agent re-fetches a lease it can't renew: the
  process gets a new credential two thirds into the old one's life, `roll run --watch` restarts the
  command with it, and a client's change callback gets it (with `revokeOnStop`, the old lease is
  revoked once the callback took the new one). A read that fails is tried again as a change's is.
  The Lambda extension renews nothing on a schedule: it keeps a folder with dynamic credentials
  only until a fifth of its first lease's life is left and reads it again on the next request, so
  it gets a new one the same way.
- **A server before `lease_ends`.** A lease whose end the answer doesn't say is renewed 10 minutes
  after it was issued (`renewMs`, `RenewEvery`, `renew_every`, Java's `renewEvery`), as every watch
  did before, and from then on as its renewal's answer says.

`sdk/testdata/lease-schedule.json` holds the schedule's cases; roll-cli's and each client's tests
check them (`leases.rs`, `leases.test.ts`, `leases_test.go`, `TheRenewalSchedule`,
`theRenewalScheduleMatchesEveryClients`, `TheRenewalScheduleMatchesEveryClients`,
`TheRenewalScheduleTest`).

**Revoking.** `roll run --watch` revokes the leases a restart replaced once the command that held
them has stopped, and its last ones when the command ends (`--keep-leases` leaves them to their
TTL). A client's watch does the same when asked to: `revokeOnStop` (Go's `Watch.RevokeOnStop`,
Python's and Ruby's `revoke_on_stop`, Java's `WatchOptions.revokeOnStop(true)`, .NET's
`WatchOptions.RevokeOnStop`). A lease a change replaced is revoked once the change callback has
taken the new values (one it threw on keeps the old ones, which are revoked once a later change is
taken or the watch stops), and the current ones when the watch stops: TypeScript's `stop()` (its
promise settles once they're revoked), Go's `ctx` ending (before `Watch` returns), Python's and
Ruby's `stop` (before `watch` returns), Java's `close()` and .NET's `Dispose`/`DisposeAsync`
(after the watch's loop ends). It's off by default: what a watch hands on can outlive it (a file
it wrote, a process it configured), and a lease left alone ends with its TTL. Revoking is best
effort: a failure goes to the error callback (none once stopped), and the lease ends with its TTL.

## On Windows

`roll` builds for Windows on x86_64 and ARM64 (`x86_64-pc-windows-msvc`,
`aarch64-pc-windows-msvc`; `.github/workflows/release-cli.yml` publishes their zips next to the
tarballs, and checks the x86_64 build on every pull request that touches `crates/roll-cli`).

- **Installing.** `irm https://roll.sh/install.ps1 | iex` puts `roll.exe` in
  `%LOCALAPPDATA%\Programs\roll` and on your PATH, after checking it against the release's
  `SHA256SUMS` and, with gh logged in, its build provenance (`gh attestation verify`), as
  `install.sh` does (a mismatch installs nothing; `ROLL_VERIFY=attestation` requires the
  provenance check). For a server, from an
  administrator's PowerShell, `& ([scriptblock]::Create((irm https://roll.sh/install.ps1))) -System`
  installs into `%ProgramFiles%\roll` for every account. Each release also carries a Scoop manifest
  (`scoop install https://github.com/roll-sh/roll/releases/download/cli-v<version>/roll.json`) and
  winget's manifests (`roll-winget.zip`, `RollSh.Roll`, from the templates in `deploy/cli`).
- **rolld** has no Windows build (it and its stores call Unix APIs directly): run it in WSL or on a
  Linux server. Its Linux and Apple silicon macOS tarballs are in the same release (no Intel
  macOS one: build it from a clone there), and `install.sh --with-rolld` installs one.
- **What works as on Linux**: `roll login` (the logins in `%APPDATA%\roll\logins.json`, which
  only you and the Administrators may open), `roll run` with masking and `--watch`, `roll secrets
  scan` and `render`, every other `roll secrets` command, and `roll secrets agent`, which can be a
  service ("A local agent"). A file roll keeps private (the agent's token file, `render`'s output,
  an `ssh` key) gets an access list of you and the Administrators before its first byte is
  written: the 0600 of Windows.
- **`roll run`**: Windows has no exec, so the command is always roll's child, its environment
  still set by name (never on its command line), and roll exits with its exit code. Ctrl-C and
  Ctrl-Break reach the command from the console themselves, so roll doesn't pass them on; closing
  the console, logging off or shutting down ends the command (Windows has no SIGTERM to pass).
  `--watch` restarts the command by ending it at once rather than after a SIGTERM: the command
  runs in a job object (kill on close), so ending it ends what it started too (`npm.cmd`'s node),
  and so does roll exiting.
- **What refuses, and says so**: `roll secrets mount` (a named pipe on Windows can't be opened as a
  file: run the tool with `roll run` instead), `roll agent login` and `roll agent up` (roll code
  agents' daemon runs on Linux and macOS, or in WSL; `roll agent automation` works), and `roll
  code`'s queuing on GitHub while roll is down.

## Terraform

`sdk/terraform-provider-roll` manages roll secrets as code, as Doppler's and Infisical's providers
do. It speaks the same HTTP API as the CLI and the clients, with a roll token or the operator's.

- **`roll_secrets_environment`** ensures an environment (`PUT …/environments/{env}`) and sets its name,
  whether it's protected, and its `approvals` and `approvers`. The policy is only written when one of
  those changes; approvals and approvers left out of the configuration stay as the dashboard set
  them, and the notify URL is never touched. Destroying one passes its confirmation.
- **`roll_secrets_folder_policy`** is a folder's change policy (`PUT …/folder-policies?path=`):
  `environment`, `path`, `approvals` (1 by default) and `approvers`, changed in place; imported by
  `prj_…/<environment>/<path without its leading />`.
- **`roll_secret`** is one key in a folder: a value, or a `link` to a resource on the canvas. On
  refresh it reads the stored value back (`resolve=false`, references as written; the token needs
  `reveal`), so a change made outside Terraform shows in the plan. A key that only shows through a
  base or an import isn't the resource's. In a protected environment a write opens a change
  request instead, which Terraform reports as an error.
- **`roll_secrets_identity`** is a workload identity (CI's OIDC login) and **`roll_secrets_sync`** a
  sync to a platform. roll changes neither in place, so every attribute replaces them. roll makes
  identities for people and the operator only, never for a token. A sync's `target` is sensitive
  (a webhook's or notify's URL is often a deploy hook with its token in the path), so plans and
  diffs show none of it, but it's in the state as written. roll lists it by host only, so a target
  changed outside Terraform isn't seen; its signing secret (webhooks) is shown
  once and kept, sensitive, in the state.
- **`roll_secrets_token`** is a token for CI or a service: a roll token with one rule on the
  project's secrets, made through `POST /v1/access/tokens` as the dashboard's New token. Its
  secret is in the state (sensitive). Any change replaces it, and destroying it revokes it.
- **`roll_machine_client`** is roll-access's: a machine client that signs in with CI's own OIDC
  token or a public key, never a secret (docs/permissions.md, "Machine clients"). It needs the operator's token.
- **`data.roll_secrets_values`** is an environment's resolved values, for another provider. It
  never issues a dynamic credential (`dynamic=false`): each plan and refresh would issue one, kept
  in the state with nothing to renew or revoke it. Those keys are left out and named in
  `dynamic_keys`; the ephemeral `roll_secrets_values` reads them (`dynamic = true`, revoked when the
  run ends).
- **What a project registers itself**: **`roll_secrets_ca`** (domains, `allow_ip`, `max_days`; the
  CA's `certificate` out), **`roll_secrets_ssh_ca`** (principals, host domains; its `public_key` and
  `known_hosts` out), **`roll_secrets_transit_key`** (an encryption key, with `deletion_protection` on by
  default: what it encrypted can't be read once it's destroyed, so a rename or removal fails until
  it's turned off) and **`roll_secrets_outside_database`**
  (roles, group, CA; its admin URL `admin_url_wo` is write-only, Terraform 1.11+: sent once and
  sealed in roll, never in the state, and bumping `admin_url_wo_version` registers it again). roll
  changes none in place, so every attribute replaces them; keys link to them as to any resource.
- **More of what a project registers**, each imported by `prj_…/<id>` (or the id alone, in the
  provider's project). Credentials going in are write-only (Terraform 1.11+), with a `…_wo_version`
  to send a new one:
  - **`roll_secrets_rotator`**: its name and URL change in place (`PATCH`). A URL that carries a
    token goes in `url_wo` (bump `url_wo_version` to send a new one, in place), never in `url`,
    which is in the plan and the state. Its signing secret is shown once, so it's kept, sensitive,
    in `secret` from creation. Changing `rotate_secret` (a keepers map) rotates it
    (`…/rotate-secret`) and keeps the new one.
  - **`roll_secrets_audit_sink`**: an HTTPS endpoint (`url`, sensitive), or `bucket:`, `search:` or `stream:` on the
    canvas. A SIEM `format` takes `token_wo`. A roll sink's signing secret is kept in `secret`.
  - **`roll_secrets_github_app`**: `private_key_wo`, never returned.
  - **`roll_secrets_aws_role`** and **`roll_secrets_aws_user`**: both change in place (`PATCH`),
    except a user's IAM user name.
  - **`roll_secrets_cloud_account`**: `cloud = "gcp"` or `"azure"`, with that cloud's fields.
  - **`roll_secrets_saas_rotator`**: `vendor`, `target` (JSON, `jsonencode({…})`; roll's defaults
    and lowercased hosts aren't a change), `credential_wo` and `credential_expires_at` (RFC 3339),
    and for Cognito `retire_original` (below). Bumping `credential_wo_version` replaces the
    credential in place (`PATCH …/saas/{id}`), as do a new name, a new date and `retire_original`;
    another vendor or target replaces the registration. `vendor` takes the names in "SaaS
    rotators"' table: the provider's `TestSaasVendorsAreRolls` reads that table, and roll-secrets'
    `the_vendor_table_is_every_vendor` checks it against its own vendors.

  Sinks, Apps and accounts have no `PATCH`, so every attribute replaces them.
- **Project settings**, imported by `prj_…`:
  - **`roll_secrets_required_keys`** owns the project's whole required list (`PUT …/required`), so
    keep one per project; destroying it requires nothing.
  - **`roll_secrets_kms_key`** is the customer-managed key (`PUT`/`DELETE …/kms`): a new ARN changes
    in place, and destroying it unwraps the data key.
  - **`roll_secrets_project`** is the project's own settings (`PATCH /v1/secrets/projects/{project}`):
    `leak_rotate` (`managed` or `off`), `history_days` (0 keeps old values forever) and
    `validity_checks` (`on` or `off`). One left out keeps roll's; only what differs from roll's is
    written, and destroying it leaves them as they are.
- **`roll_secrets_policy`** is roll secrets' policy ("Guardrails"; `PUT /v1/secrets/policy`, the
  operator's token or an admin's), one per server, imported by `policy`: `production_approvals`,
  `leaks_rotate` (`managed`), `sync_kinds`, `no_stored_cloud_keys`, `max_token_days` and
  `no_breakglass`. It owns
  the whole policy, so a floor left out has none, and destroying it removes every floor.
- **Without values in the state** (Terraform 1.10 and 1.11+), as Vault's and AWS' providers allow:
  - **`ephemeral "roll_secrets_values"`** reads an environment for one run, never into the plan or
    the state; it feeds another provider's configuration or a write-only argument. Strict: a key
    that doesn't resolve fails the run. With `dynamic = true` a dynamic link issues a credential for
    the run, and closing the run revokes its lease.
  - **`value_wo`** on `roll_secret` writes a value write-only: it's sent and never kept, and
    `value_wo_version` is bumped to write a new one (Terraform can't see a write-only value
    change). Such a value isn't read back, so a change made outside Terraform isn't seen.

`value` and the data source still land in Terraform's state, as with every provider: keep that
state as private as the values, or use the two above. Sensitive only keeps an attribute out of
plans, diffs and output; as Terraform's own docs say, the state holds every sensitive attribute
(a sync's `target`, a once-shown `secret` or `token`) in plain text, so keep it in an encrypted
backend only those who apply can read.

The provider never follows a redirect, as the Go client doesn't: Go would send the token again to
the same host over plain http, and a 307 or 308 would send a value's body again wherever it points.
rolld answering one is an error; set `api_url` to rolld's own URL.

## Pulumi

Pulumi runs the same provider through its [`terraform-provider`](https://www.pulumi.com/registry/packages/terraform-provider/)
package, which bridges any Terraform provider from a local build, with no registry release
(`sdk/pulumi`). In a Pulumi project:

```sh
(cd path/to/roll/sdk/terraform-provider-roll && go build -o "$OLDPWD/bin/terraform-provider-roll" .)
pulumi package add terraform-provider ./bin/terraform-provider-roll   # sdks/roll: @pulumi/roll, pulumi_roll, Go
pulumi config set roll:apiUrl https://api.roll.example
pulumi config set roll:project prj_…
pulumi config set --secret roll:token rlt_…
```

```ts
import * as pulumi from "@pulumi/pulumi";
import * as roll from "@pulumi/roll";

const staging = new roll.SecretsEnvironment("staging", { slug: "staging", name: "staging" });
new roll.Secret("stripe", {
  environment: staging.slug,
  key: "STRIPE_KEY",
  valueWo: new pulumi.Config().requireSecret("stripeKey"),
  valueWoVersion: 1,
});
const ci = new roll.SecretsToken("ci", { name: "ci", environments: [staging.slug], actions: ["read", "reveal"] });
export const token = ci.token; // a Pulumi secret
```

Every resource and both data sources (`getSecretsValues`, `getAppService`) are there. Each machine
that runs the program needs the binary at the path in `Pulumi.yaml`, and `pulumi install` generates
the SDK from it. `sdk/pulumi/sdk.sh` generates the SDKs outside a project. Where Pulumi differs:

- **No values out of the state.** Pulumi has no ephemeral resources, so there's no
  `roll_secrets_values` for one run and no dynamic credential revoked when the run ends. Pulumi also
  keeps every input in the stack's state, so `valueWo` is there as `value` is. Both are encrypted by
  the stack's secrets provider, and `valueWo` is never read back. To keep values out of a state
  entirely, read them where they're used (`roll run`, the clients) instead of through Pulumi.
- **Secrets.** Anything the provider marks sensitive is a Pulumi secret, encrypted in the state: the
  provider's token, `value`, `valueWo`, a token's `token`, a sync's `signingSecret`, an app variable's
  value, a service's `gitToken` and a notification target's `url` and `secret`. A function's results
  aren't: wrap `getSecretsValuesOutput(…).values` in `pulumi.secret()` before it reaches a stack
  output or another resource.
- **Names.** Pulumi auto-names an optional `name` (an environment's becomes `staging-1a2b3c4`): set
  it.

`sdk/pulumi/e2e.sh` runs `pulumi up` and `pulumi destroy` against the provider's fake rolld.
## GitHub Actions
`sdk/github-action` puts an environment into a job, as Doppler's and Infisical's actions do. It
takes `api-url`, `identity` (a workload identity for the repository: `roll secrets identities add
ci --github owner/repo --for-env staging`) or `token`, and `environment`, and needs `permissions:
id-token: write`. A job using it: [GitHub Actions](secrets/platforms.md#github-actions).
- The job logs in with its own OIDC token (audience: the API's URL), so no token sits in the
  repository's settings; `token` takes a roll token instead.
- Every value whole and each of its lines, the OIDC token and the roll token are masked
  (`::add-mask::`) before anything else is printed, escaped as the runner decodes a workflow
  command's data (`%`, CR and LF, as `@actions/core`'s `setSecret`), so a value holding `%25` is
  masked as itself. A plain `http://` `api-url` to anything but loopback is refused unless
  `insecure-http: true` ("Plain http:// stays on this machine"). Values are exported to `GITHUB_ENV` (or, with `export: false`, the
  step's outputs) inside a random heredoc delimiter no value contains, so a multi-line value
  (a PEM key) arrives whole and can't add variables of its own. A key that doesn't resolve fails
  the step, naming it.
- A value whose name steers the runner's own programs (`roll run`'s list: `PATH`, `NODE_OPTIONS`,
  `LD_PRELOAD`, `BASH_ENV`, `GIT_*`, `*_OPTS`…) isn't written to `GITHUB_ENV`, where it would reach
  every later step: it's named (`not set for later steps …: NODE_OPTIONS`), still masked, and left
  out of `keys`. So is one that's the runner's own (`ACTIONS_*`: the job's OIDC request; `INPUT_*`:
  later actions' inputs; `RUNNER_*`), in the Action only (`action_prefixes`: a folder's
  `RUNNER_`-named value is normal under `roll run`). `allow: NODE_OPTIONS` (comma- or
  space-separated, any case) exports one anyway. GitHub's runner refuses `NODE_OPTIONS` from `GITHUB_ENV` itself since 2.309.0
  ([changelog](https://github.blog/changelog/2023-10-05-github-actions-node_options-is-now-restricted-from-github_env/)).
  The step's outputs (`export: false`) steer nothing and get every value.
- No dependencies: Node's own `fetch`, nothing to bundle or audit. No call to roll follows a
  redirect (`redirect: "manual"`): a 3xx fails the step naming the status, so the job's OIDC token
  goes nowhere else ("No client follows a redirect").
- **Dynamic credentials are left out** (`dynamic=false`) and named, as Ansible and the CSI provider
  read: each read issues one, and nothing would revoke it when the job ends. `dynamic: true` reads
  them; each then works until its lease's TTL.
- **`client-id: mcl_…`** signs the job in to roll for any product as a trusted machine client
  (docs/permissions.md, "Machine clients": `roll token client create --github owner/repo`), with
  the same OIDC token, and exports that token, masked first, as `ROLL_TOKEN`; with an
  `environment` it then reads the values with it. It can't be combined with `identity` or `token`.
- **`scan: true`** guards a repository on GitHub the way roll code guards the ones it hosts: the
  lines a pull request adds (`git diff base...HEAD`; check out with `fetch-depth: 0`) are cut into
  candidates as `roll secrets scan` cuts them and checked with `POST …/leaks` (fingerprints; only
  values the token may reveal), and each stored value found fails the check with an annotation on
  its file and line naming the key and environment, never the value.
## Ansible
`sdk/ansible` is the `roll.secrets` collection, as Vault's `community.hashi_vault` and 1Password's
`onepassword.connect` are, built on the Python client (`sdk/python/roll_secrets`) with the same
settings (`ROLL_API_URL`, `ROLL_TOKEN` or `ROLL_IDENTITY` with an OIDC token, `ROLL_PROJECT`):
```yaml
- ansible.builtin.template: { src: api.env.j2, dest: /etc/api.env, mode: "0600" }
  vars:
    db_url: "{{ lookup('roll.secrets.secret', 'DB_URL', environment='production', path='/api', project='shop') }}"
  no_log: true
- roll.secrets.secret: { environment: staging, key: LOG_LEVEL, value: info }   # or state: absent
  delegate_to: localhost
```
- The lookup returns values, or a folder with `as_dict=true`, marked unsafe so Ansible never
  templates them. It reads with `dynamic=false`: a playbook renews no lease, so dynamic keys are
  left out and none is issued unless `dynamic=true` asks. Reads go through the client's cache
  (`cache_ttl`, 30 s), which spans one task's worker process.
- The module sets or deletes one key and is idempotent (the same value writes nothing). Check mode
  compares the stored value on the host running the module (`reveal`), and the result never holds
  the value (`value` is `no_log`). Errors name the key and roll's message, never a value.
## Azure Pipelines

A pipeline logs in with its own OIDC token, as GitHub Actions' jobs do: nothing long-lived in its
variables. Azure DevOps signs a pipeline's token as its organization
(`iss` `https://vstoken.dev.azure.com/<organization id>`, the GUID in `$(System.CollectionId)`),
for Azure's audience (`aud` `api://AzureADTokenExchange`; a pipeline can't ask for another), with
the pipeline as its subject (`sub` `p://<organization>/<project>/<pipeline>`). The identity's
command and a pipeline using it: [Azure Pipelines](secrets/platforms.md#azure-pipelines).

With `ROLL_IDENTITY` set and no `ROLL_TOKEN`, roll asks Azure for the token itself
(`POST $(System.OidcRequestUri)?api-version=7.1` with the job's access token, which a script sees
only when its step maps `SYSTEM_ACCESSTOKEN: $(System.AccessToken)`; the answer's `oidcToken`) and
logs in. Elsewhere, put the token in `ROLL_OIDC_TOKEN` yourself. The dashboard's
New identity has an Azure Pipelines choice that fills in the issuer and audience.

- The audience is Azure's, not roll's, so a token the pipeline got for Azure itself would also
  log in here: that's why the subject names one pipeline exactly. A pipeline's subject is its
  name, and two pipelines in different folders of one project can share one, so whoever may
  create a pipeline in that project could make another `deploy`. For production, use a service
  connection instead, whose use its own pipeline permissions, approvals and checks guard: an Azure
  Resource Manager connection with workload identity federation, `ROLL_AZURE_SERVICE_CONNECTION`
  set to its id, and the identity's issuer and subject copied from the connection's "Workload
  Identity federation details" (older connections: `sc://<organization>/<project>/<connection>`
  from the organization's issuer; newer ones: Entra's issuer and an `/eid1/…/sc/<organization id>/<connection id>` subject).
- Roll treats Azure's issuers like the shared ones: an identity whose subject could match more
  than one pipeline or connection is refused.

## Kubernetes
Three ways, as the best products offer, and the local agent beside the app, which [the
injector](#a-kubernetes-injector) adds to the pods that ask (the steps for each:
[Kubernetes](secrets/platforms.md#kubernetes)):
- **Mounted (`sdk/csi-provider`)**: a provider for the [Secrets Store CSI
  Driver](https://secrets-store-csi-driver.sigs.k8s.io), as Vault's, AWS', Azure's, GCP's and
  Infisical's: a pod's volume gets an environment's values as files when it starts, and no
  Kubernetes Secret is made (nothing in etcd) unless the SecretProviderClass asks the driver to
  sync one. Each pod logs in with its own service account token (the driver's `tokenRequests`,
  audience the API's URL) through a workload identity, so a pod reads only what its service
  account's identity allows; the cluster's keys can be pinned (#57) where roll can't reach its
  issuer. Without an identity, a roll token from the volume's `nodePublishSecretRef` (`token`).
  The read is strict: a value that doesn't resolve fails the mount (the pod waits and the event
  names the key), and on the driver's rotation the files keep what they had. Dynamic credentials
  only with `dynamic: "true"` (nothing renews their leases: each ends with its TTL). The folder's
  digest is each file's version.
  ```yaml
  apiVersion: secrets-store.csi.x-k8s.io/v1
  kind: SecretProviderClass
  metadata: { name: shop-production }
  spec:
    provider: roll
    parameters:
      api: https://api.roll.example
      identity: idn_…            # the pod's service account logs in (roll secrets identities add)
      environment: production
      path: /                    # the folder
      format: dotenv             # files (one per key: the default), dotenv or json
      file: .env                 # dotenv's and json's file name
      keys: "DATABASE_URL=db-url STRIPE_KEY"   # optional: which keys, renamed with `=`
  ```
  Install the driver with `tokenRequests[0].audience=<the API's URL>`, then the provider
  (`sdk/csi-provider/chart`, or `deploy/provider.yaml`): a DaemonSet that writes `roll.sock` into
  the driver's provider directory. It needs no Kubernetes permissions. A pod's token goes only to
  an `https://` API (`-allow-http` for a cluster-local rolld). Which API is the provider's own
  `-api` (required; the chart's `apiUrl` and `apis`): a class leaves `api` out or picks one of
  them, never another URL; and only a token for roll's audience is sent (`-audience`, else the
  API's URL), never one the driver minted for another provider (AWS's, Azure's, Vault's); a mount, login and read together, takes 30 s at most.
  No call follows a redirect (the Go client's rule): a proxy answering 307 or 308 fails the mount,
  and the pod's token goes nowhere else. The driver's tokens are bound to their pod, so every pod
  logs in once (its rotation polls and other volumes reuse that login for 5 minutes), and logins
  are capped at 120 a minute per identity and 240 per client address: a rollout of more pods than
  that a minute behind one identity, or a cluster behind one NAT address, waits on 429s while
  kubelet retries the mounts.
  `format: dotenv` quotes each value as every `.env` roll writes is ("Quoting" under `roll run`:
  the provider's Go port of `dotenv_value`, checked against the same table of cases), so a pod
  that sources the mounted file gets each value back, a certificate's line breaks included, and
  runs nothing in it.
- **Pull (`sdk/kubernetes-operator`)**: a `RollSecret` names an environment and a folder (and a
  project or an identity, when not the operator's own), and the operator keeps a Secret beside it
  in step. It logs in with its own service account token through a workload identity, so roll
  holds no credential for the cluster. It long-polls each RollSecret's digest
  (`…/digest?since=&wait=`), so a change reaches the Secret within seconds, and checks every 30 s
  anyway; it reads values only when the digest moved; it writes only Secrets it made (labelled, owned by their RollSecret, so they go with
  it) and leaves a same-named Secret someone else made alone; values that don't resolve leave the
  Secret as it was. Its status says what happened. Outside the operator's own namespaces a
  RollSecret logs in as a service account of its own namespace (`spec.serviceAccountName`, a
  10-minute token the operator requests), so creating a RollSecret never reaches what the
  operator's identity, or another team's, reaches. The operator may request a token for any
  service account, so it logs in as one only when the service account opts in: its
  `roll.sh/rollsecrets` annotation names the RollSecret, or is `*`. `create rollsecrets` in a
  namespace means "may act, through roll, as the service accounts there that opted in"; only
  whoever may edit a service account opts it in, and the annotation is read on every pass. A
  RollSecret whose service account hasn't opted in stops syncing, its Secret as it was: its
  `Ready` condition is `False` (reason `ServiceAccountNotOptedIn`), `status.error` names the
  annotation, and a Warning event says it (the operator's README, "Upgrading"). The chart's
  `watchNamespaces` (least privilege, documented first) grants a Role and a RoleBinding in each
  listed namespace and nothing cluster-wide, and the operator lists RollSecrets there alone
  (`ROLL_WATCH_NAMESPACES`); left out, as before, a ClusterRole reaches every namespace.
  `spec.rolloutRestart` names the Deployments, StatefulSets and DaemonSets that read the Secret: a change restarts them (`kubectl rollout
  restart`'s annotation), each one that opts in with a `roll.sh/restart-on` annotation naming the
  RollSecret (so a RollSecret's author can't restart a workload that didn't ask). One that couldn't
  be restarted waits in `status.pendingRestarts` and is tried again on every pass. The operator
  never reads a dynamic credential (`dynamic=false`): each read would issue one, and its lease ends
  at its TTL without moving the digest, so the Secret (and pods' environment, until they restart)
  would hold a dead credential with nothing saying so. Those keys are left out of the Secret, named
  in `status.dynamicKeys` and in a Warning event (`DynamicKeysLeftOut`); a pod reads them itself (the
  CSI provider with `dynamic: "true"`, or a client).
- **Push (the `kubernetes` sync)**: roll writes a Secret with credentials for the cluster it holds,
  sealed. For clusters roll can reach and the operator can't run in.

**Images.** Each `cli-v*` release publishes three to ghcr.io, for linux/amd64 and linux/arm64,
tagged with its version (`cli-v0.3.0`: `0.3.0`) and `latest` (only the release GitHub marks Latest,
so re-publishing an older one leaves it, and never a prerelease):
`ghcr.io/roll-sh/roll` (the release's own Linux `roll`, not rebuilt: the sidecar's),
`ghcr.io/roll-sh/roll-secrets-operator` (the operator and the injector) and
`ghcr.io/roll-sh/roll-secrets-csi-provider`. `.github/workflows/release-images.yml` builds them once
the release exists, from the tag's own commit (`refs/tags/<tag>`, checked against GitHub's tag) with
its actions pinned by commit, its base images by digest and no build cache, with build provenance
and an SPDX SBOM for each platform (what syft finds in it: the crates compiled into `roll`, from
the list `cargo auditable` puts in the binary; the Go modules; the base's Debian packages), each
signed by the workflow and pushed next to the image:

```sh
gh attestation verify oci://ghcr.io/roll-sh/roll:<version> --repo roll-sh/roll \
  --signer-workflow roll-sh/roll/.github/workflows/release-images.yml
# The SBOMs: one statement a platform, its SPDX document in .verificationResult.statement.predicate.
gh attestation verify oci://ghcr.io/roll-sh/roll:<version> --repo roll-sh/roll \
  --signer-workflow roll-sh/roll/.github/workflows/release-images.yml \
  --predicate-type https://spdx.dev/Document --format json \
  --jq '.[].verificationResult.statement.predicate'
```

The CLI's and rolld's tarballs and zips have theirs as release assets (`<asset>.spdx.json`, in
`SHA256SUMS`), attested for the asset in the same way
([getting started, step 0](secrets/getting-started.md#0-no-server-yet)). The
charts and `deploy/` manifests name their own version's images; the `roll` image runs as non-root
(65532) on a read-only root filesystem, as any user a pod names.

Access *to* a cluster is the other way round: roll issues short-lived service account tokens per
lease (["Kubernetes service-account tokens"](#kubernetes-service-account-tokens)).
## A Kubernetes injector
`operator inject` (`sdk/kubernetes-operator/injector.go`: the operator's image, a Deployment of its
own; `injector-chart`, or `deploy/injector.yaml`) is a mutating admission webhook that adds [the
local agent](#a-local-agent) to a pod that asks for it, as Vault Agent Injector and Infisical's
agent injector do, so nobody writes the sidecar's manifest by hand. What it adds is exactly that
manifest ([A sidecar](secrets/platforms.md#a-sidecar)):

- **It holds no roll credential and never calls roll.** It only changes pods. The sidecar logs in
  as the pod's own service account (a projected token, `expirationSeconds: 3600`, with roll's
  audience: the chart's `roll.audience`, else the API's URL, as for the operator and the CSI
  provider) through the workload identity the pod names, so the identity's subject
  (`system:serviceaccount:<namespace>:<service account>`) decides who may use it, as it would for
  a hand-written sidecar. A pod gets nothing its author couldn't have written; the injector never
  widens what an identity allows.
- **Who asks.** The webhook sees only pods labelled `secrets.roll.sh/inject: "true"`
  (`objectSelector`) in namespaces labelled `secrets.roll.sh/injection: enabled`
  (`namespaceSelector`), never `kube-system` or the injector's own namespace; the injector checks
  the label and `kube-system` again itself. A pod without the label is never changed, whatever its
  annotations say.
- **`failurePolicy: Fail`.** A pod that asked for the agent and can't get it isn't made (its
  controller tries again), rather than started without its sidecar, where its first read fails or
  it falls back to something worse. Because only labelled pods in labelled namespaces reach the
  webhook, an injector that's down blocks only them. `Ignore` is the chart's `failurePolicy` for
  whoever prefers the other risk.
- **What a pod sets.** Annotations, all under `secrets.roll.sh/` (the group of the operator's
  `RollSecret`, scoped to secrets; label and annotations side by side):

  | Annotation | |
  | --- | --- |
  | `identity` | the workload identity (`idn_…`), required |
  | `environment` | the environment a read that names none reads, required |
  | `project` | `prj_…` (or a name); the identity's own when left out |
  | `path` | the folder a read that names none reads (default `/`) |
  | `prefetch` | `ENV:PATH,…` read before the app starts (default the environment's `path`) |
  | `write` | `dotenv` or `json`: the folder also as a file (below) |
  | `template` | the file rendered from this template instead (below; 16 KiB at most) |
  | `template-configmap` | the template from a ConfigMap in the pod's namespace, `NAME/KEY` |
  | `template-output` | the rendered file's name in `/run/roll` (default `secrets`) |
  | `template.NAME` | one more template, inline, rendered to `/run/roll/NAME` (16 KiB at most; below) |
  | `template-configmap.NAME` | one more template from a ConfigMap in the pod's namespace (`NAME/KEY`), rendered to `/run/roll/NAME` |
  | `cert.NAME` | a certificate from one of the project's CAs, `CA:NAMES` (the CA's name or `ca_…` id, then DNS names or IP addresses, comma-separated), in `/run/roll/NAME/` (below) |
  | `cert-lifetime` | how long each `cert.NAME` certificate lives, `90m`, `24h` or `7d` (5 minutes to the CA's longest; default the CA's): required with `mode: init` (below) |
  | `mode` | `sidecar` (the default) or `init`: the files written once before the app starts, and nothing running after (below) |
  | `file-group` | the group (a GID) the agent's files are shared through when its containers run as different users (else the pod's `fsGroup`, only with a `containers` list; below) |
  | `containers` | which containers get the agent (default every one, init containers too) |
  | `run-as-user` | the sidecar's user, when the pod's `securityContext` names none |
  | `port` | the agent's port on 127.0.0.1 (default 2773) |
  | `image` | the agent's image (default the chart's `agent.image`, else `ghcr.io/roll-sh/roll` at the chart's version) |
  | `cpu-request`, `cpu-limit`, `memory-request`, `memory-limit` | the sidecar's resources (defaults the chart's) |

  Each is checked strictly, and so is the pod: an annotation the injector doesn't know, a value
  that doesn't parse, `containers` naming a container the pod hasn't got, a container already
  mounting `/run/roll` or setting the variables below, a container or volume already named as the
  injector's (`roll-secrets-agent`, `roll-secrets-oidc`, `roll-secrets-template`) or a container,
  served or not, already mounting a volume of those names, `write` with a
  template or both kinds of template, or containers that run as different users that the pod
  didn't ask to share the agent's files with (below). Each is a denied admission whose message names the annotation or field (`secrets.roll.sh/port: a
  port, 1–65535 (got "99999")`), never a pod half injected.
- **A native sidecar.** The agent is the first init container, with `restartPolicy: Always`, so it
  starts before the app (and before the app's own init containers, which can read too) and runs
  beside it. Its startup probe is `exec` (`roll secrets agent --health`: the kubelet's own probes
  come from the node and can't reach the pod's 127.0.0.1), and the agent answers it only after its
  `--prefetch` and, with `write`, once its file is written, so the app's first read is answered from
  memory. An agent answering from memory while roll is unreachable is ready too (`degraded`,
  ["Ready"](#a-local-agent)); one roll refuses isn't. The injector gives it no `--fallback`, so a
  pod started while roll is unreachable waits for roll. That needs Kubernetes 1.29 or later (native
  sidecars on by default; nodes' kubelets too), and the chart and `deploy/injector.yaml` need 1.30
  (the ValidatingAdmissionPolicy under "TLS" below): the chart refuses an older cluster
  (`kubeVersion`), and the injector denies every injection on one without native sidecars
  with a message saying so (it asks the API server's `/version`), never letting through a pod whose
  sidecar the API server would silently make an ordinary init container that never ends. On an
  older cluster, write the sidecar by hand as an ordinary container.
- **The request token** is in an in-memory `emptyDir` (`medium: Memory`) only the pod's containers
  share, at `/run/roll/agent-token`. The containers it serves mount it read-only and get
  `ROLL_AGENT_TOKEN_FILE` and `ROLL_AGENT_URL` (`http://127.0.0.1:2773`) in their environment. The
  token file is 0600, so the sidecar runs as the app's user: the pod's `runAsUser` covers both,
  a container's own `runAsUser` is copied to the sidecar, and a pod that names none needs
  `run-as-user` (the app's image's user), else it's denied saying so. The sidecar drops every
  capability, has a read-only root filesystem and `RuntimeDefault` seccomp, and runs as non-root
  unless the app runs as root.
- **Containers of different users** share the agent's files through a group, as Vault Agent
  Injector's do, only when the pod asks: the group `file-group` names, or the pod's `fsGroup` when
  `containers` lists the containers the agent serves. A pod's `fsGroup` alone is no ask: every
  container gets it, a sidecar someone else added (a log shipper) too, so a pod of different users
  with an `fsGroup` and the default `containers` (all) is denied, saying to name the group or list
  the containers. The sidecar runs as the
  `run-as-user` annotation's user, else the pod's `runAsUser`, else the first container's, and
  writes the token file and its file `0640`, owned by that user and the group (`roll secrets agent
  --file-group GID --file-mode 0640`). Every container it serves (the listed ones, with a list)
  that runs as another user must
  have the group: the pod's `fsGroup` or one of its `supplementalGroups` (every container gets
  those), or the container's own `runAsGroup`; one without it is denied, naming it. The sidecar
  gets the group as its own `runAsGroup` when the pod doesn't give it to every container. A pod
  whose containers run as different users with no group at all is denied, saying how to share one.
  Containers of one user keep `0600` even with an `fsGroup`, unless `file-group` asks.
  **Every container the agent serves can read the token, and so ask the agent for every value it
  can read**, and read the file's values. A container it doesn't serve has no mount of the volume,
  whatever its groups (one that names the injector's volumes itself is denied), so list in
  `containers` only those you'd give the values to; `file-group` without a list serves them all.
  The volume stays an in-memory `emptyDir` mounted by the sidecar and, read-only, the containers it
  serves only, as the pod was made. **An ephemeral container** (`kubectl debug`) is added to a
  running pod, after the injector admitted it, by anyone allowed to update
  `pods/ephemeralcontainers`, and can mount `roll-secrets-agent` (and read the token, and so every
  value the agent can read) whatever `containers` lists, or target a container and see its
  processes and files. Treat that permission as `pods/exec`: grant it in a namespace only to those
  you'd give its pods' values. The injector's chart has a ValidatingAdmissionPolicy for it, off by
  default (`ephemeralContainersPolicy.enabled=true`, Kubernetes 1.30 or later), that refuses an
  ephemeral container mounting the injector's volumes (`roll-secrets-agent`, `roll-secrets-oidc`,
  `roll-secrets-template`) or targeting the agent's container, and, in a pod the injector changed,
  one that's privileged or adds `SYS_PTRACE` (or `ALL`): with `shareProcessNamespace` those read the
  agent's memory through `/proc`, non-dumpable as it is (`hostPID` is the pod's, fixed when it's
  made). One that targets an app container the agent serves still reaches what that container can,
  as exec into it would.
- **A file, for apps that read only one** (`write`), as Vault's templates are mostly used: the agent
  also writes its folder to `/run/roll/secrets.env` (dotenv, quoted as every `.env` roll writes) or
  `/run/roll/secrets.json`, `ROLL_SECRETS_FILE` in the app's environment, and writes it again (a new
  file renamed over it, 0600, or 0640 in the shared group) when the folder's digest moves (`roll
  secrets agent --write`, ["A local agent"](#a-local-agent)). The app reads it as it is when it
  reads it: a process that loaded it at start keeps those values until it reads it again. It's in
  the memory volume, so nothing reaches the node's disk.
- **A template** (`template`, or `template-configmap: NAME/KEY`) renders the file instead, as Vault
  Agent's templates do: `--template` (["A local agent"](#a-local-agent): `{{ .KEY }}`, `{{ .KEY |
  json }}`…, keys of the agent's own folder, or another's inside `{{ with folder "ENV" "/PATH" }}`),
  to `/run/roll/<template-output>` (default
  `/run/roll/secrets`), `ROLL_SECRETS_FILE` in the app's environment. An inline template reaches
  the sidecar as a downward API file of the pod's own annotation, a ConfigMap's as that one key
  (any ConfigMap in the pod's namespace, as the pod could mount itself), all of them in one
  projected volume read-only at `/run/roll-template` in the sidecar only; the rendered files go in
  the memory volume. The injector doesn't parse a template: a tag that doesn't parse, or a key the
  folder hasn't got, stops the agent at start with a message naming it (its log, `kubectl logs -c
  roll-secrets-agent`), so the pod doesn't start.
- **Several templates.** `template.NAME` (inline) and `template-configmap.NAME` (`NAME/KEY`) each
  add one, rendered to `/run/roll/NAME` (`--render`, ["A local agent"](#a-local-agent)), beside
  the pod's `template` or `write` file or without one; the app finds them by name (only the pod's
  own file is `ROLL_SECRETS_FILE`). A pod has 32 files at most, its `write` or `template` file
  included (the agent writes no more; the pod is denied at admission), each inline template 16 KiB at most
  (and the pod's annotations 256 KiB together, Kubernetes' limit). A file named twice (two
  templates of one `NAME`, or a `NAME` that's the `template-output`, `secrets.env` or
  `secrets.json` too), a `NAME` that isn't a file name, and `agent-token` are denied. Named
  templates need an agent image with `--render` (this release's or later): an older `image`
  annotation's agent stops at start saying it doesn't know the flag.
- **A certificate** (`cert.NAME: CA:NAMES`, `mesh:web.shop.svc.internal,10.0.0.5`), for a pod that
  serves or presents mTLS without cert-manager: the agent keeps one in `/run/roll/NAME/`
  (`cert.pem`, `key.pem`, `chain.pem`), its key made in the pod, the certificate renewed before it
  ends (`--cert`, ["A local agent"](#a-local-agent)). Three files of the pod's 32, eight
  certificates at most; a `NAME` another file has is denied. The names are checked against the
  CA's policy by roll, so a name outside it stops the agent at start, naming it. Give the identity
  the pod names the CA (`roll secrets identities add … --for-env production --action read --action
  reveal --sign-ca mesh`, ["A login kept for certificates"](#certificates)): every pod gets a login
  that signs under that CA and reads its values, and writes no value. Not `write`: it would let
  every pod with the annotation overwrite the environment's values. Needs an agent image with
  `--cert` (this release's or later).
- **Init mode** (`mode: init`), as Vault's `agent-pre-populate-only`, for jobs and batch pods that
  read their files once: the agent is a plain init container (no `restartPolicy: Always`, no probe),
  the first one, running `roll secrets agent --once` with the pod's `write`, templates and
  certificates. It writes every file and exits 0, and the app's containers (its init containers
  too) start after; any file it can't write (roll refuses, a key doesn't resolve, no answer) exits
  non-zero, so the pod doesn't start without its files (the kubelet retries it as any init
  container). Nothing listens and there's no request token: the containers mount the memory volume
  read-only and get only `ROLL_SECRETS_FILE` (with `write` or `template`), never `ROLL_AGENT_URL` or
  `ROLL_AGENT_TOKEN_FILE`; `port` and `prefetch` are denied, and so is a pod with no file. **Nothing
  is kept up to date**: a change to the folder after the pod started isn't followed, a certificate
  isn't renewed (it lives its lifetime), and a dynamic credential's
  lease isn't renewed (it ends at its TTL, while the job may still use it). A pod that runs longer
  than its values stay right wants the sidecar. So `cert.NAME` with `mode: init` is denied unless
  the pod says how long the certificate lives (`cert-lifetime`, longer than the pod runs, within
  the CA's longest): the CA's default, 30 days, would quietly end under a pod that runs longer. It
  needs no native sidecars, so it works on any
  cluster the chart installs on.
- **No command after a render.** The injector sets no `--on-render`, and no annotation asks for
  one. A command runs in the agent's container, whose image (distroless, `roll` alone) has nothing
  else to run, and it can't reach the app's processes: telling one to reload needs
  `shareProcessNamespace`, which shows every container's processes to every other one, with
  their command lines, their environment (`/proc/<pid>/environ`) and their root filesystem to any
  of the same user, so the app's values and the agent's token to a log shipper beside them, and
  even then which process is the app's is a guess. An app that loads its file at start reads it
  again on its own: on a change to the file (it's replaced, so watch the folder), or on a timer;
  or it asks the agent over HTTP, which always answers the current values. A sidecar you write
  yourself ([A sidecar](secrets/platforms.md#a-sidecar)) can use `--on-render` with an image of
  your own.
- **Idempotent.** The injector marks a pod it changed (`secrets.roll.sh/injected`); a pod with the
  mark and the sidecar (a reinvocation, a copy of an injected pod) is left as it is, and a pod
  re-created by its controller is a new pod from its template, injected once. A pod with the mark
  but no sidecar is denied.
- **TLS, as Vault's injector does it.** At start it makes its own CA and a serving certificate for
  its Service, in memory only, and writes the CA into its own `MutatingWebhookConfiguration`'s
  `caBundle`: its RBAC is `get` and `patch` on that one object by name, and nothing else (no pods,
  Secrets or service accounts), and it changes only the webhooks in it that call its Service. RBAC
  can't limit a patch to one field, so a `ValidatingAdmissionPolicy` (with its binding, in the chart
  and `deploy/injector.yaml`) refuses any update of that object by the injector's service account
  that changes anything but `webhooks[*].clientConfig.caBundle`: not a selector, a rule, the Service
  or URL it calls, a webhook added, removed or renamed, nor the object's labels, annotations, owners
  or finalizers. A stolen injector token can't widen whose pods are sent where, only change the CA
  its own Service is checked with.
  Its fields are compared one by one, so a field a later Kubernetes adds to a webhook isn't
  compared until the policy names it. Anyone else's updates (an admin's, Helm's) aren't matched. It
  checks again every 30 s, so an upgrade that put an empty `caBundle` back is mended within one. Each
  start's CA replaces the last, so this mode runs one replica; until the CA is written (a few
  seconds after a start), pods that ask are refused and retried. With cert-manager
  (`certManager.enabled`, your issuer or a self-signed one) the certificate is cert-manager's,
  reloaded when it rotates, its cainjector writes the `caBundle`, the injector needs no RBAC (and
  the chart ships no policy), and it can run more replicas.
- **Logs** name pods, namespaces and the reason for a denial, never a value (the injector never
  sees one).

The webhook's tests (`injector_test.go`, AdmissionReview fixtures in `testdata/`): the exact patch
and the pod after it, a pod that didn't opt in, a second admission, a bad annotation, containers
of different users sharing through the pod's `fsGroup` with a `containers` list (the exact patch,
with a ConfigMap's template; the unlisted container untouched), denied with only the `fsGroup`,
served through an annotation's group, and denied with no group, an inline template, several
templates (inline and from a ConfigMap, beside the pod's own and beside `write`, and the files
named twice, bad names and too many denied), init mode (the exact patch, with a certificate; a
port, a prefetch, no file and a bad certificate denied; a 1.28 cluster taking it), and the TLS bootstrap against a fake API server. The steps: [The
injector](secrets/platforms.md#the-injector).
## AWS Lambda
`sdk/lambda-extension` is a layer, as AWS's Parameters and Secrets Lambda Extension: it answers a
function's values on `127.0.0.1:2773` (`GET /secrets?env=&path=` as JSON, `GET /secrets/{KEY}` as
text, each with `X-Roll-Token: $AWS_SESSION_TOKEN`), loads `ROLL_PREFETCH` folders before the first
invocation, and keeps them `ROLL_CACHE_TTL` (300 s), then revalidates with a 304; a folder with a
dynamic credential is kept only within its lease, read once for requests that ask for it at the
same time (one credential), and its leases are revoked at SHUTDOWN. It logs in as a workload identity with a JWT STS
signs for the function's own role (`GetWebIdentityToken`, IAM's outbound identity federation: the
account's own issuer, `sub` the role's ARN), so neither the function nor its configuration holds a
roll token; `ROLL_TOKEN` otherwise. Not yet run against a real account (its README, "Gaps").
Setting it up: [AWS Lambda](secrets/platforms.md#aws-lambda).
## A local agent
`roll secrets agent` is the Lambda extension's surface for every other machine (EC2, ECS, a
Kubernetes pod's sidecar, a VM, a laptop), as AWS's Secrets Manager Agent is for Secrets Manager.
It's a subcommand of the `roll` binary (`crates/roll-cli/src/secrets/local_agent.rs`): nothing else
to install. An app moves between it and the Lambda extension unchanged:

- It listens on **127.0.0.1 only** (`--port`, 2773 by default as the extension's; `0` picks one and
  prints it). There's no flag for another address: values never leave the machine (or the pod).
- `GET /secrets?env=production&path=/` answers the folder's values as a JSON object, `GET
  /secrets/{KEY}?env=…&path=…` one value as text, and `GET /health` whether it's ready (below).
  `env` defaults to the agent's `-e` (or `ROLL_ENV`, or the directory's
  setup), `path` to its `--path`, else `/`. Errors are `{"error", "code"}`, naming keys and folders,
  never a value: 404 `not_found`, 409 `unresolved` (`/secrets` answers a folder only when every key
  resolves), 403 `withheld` for a key this login isn't given (sensitive, or an untrusted
  caller's), roll's own 403, 404, 409, 423 and 429 (its 401, the agent's login refused after
  logging in again, as a 403), and 502 for anything else. Every answer is
  `Cache-Control: no-store`.
- **The request token.** Every request but `/health` carries `X-Roll-Token` (the extension's header)
  with the contents of `--token-file` (`ROLL_AGENT_TOKEN_FILE`; by default
  `$XDG_RUNTIME_DIR/roll/agent-token`; Windows: `%LOCALAPPDATA%\roll\agent-token`), which the agent
  makes with 32 random bytes, 0600 (on Windows: you and the Administrators), when it
  doesn't exist (`ROLL_AGENT_TOKEN` gives the value itself instead). Without it, or with another,
  the answer is a 401 that says nothing more. A server-side request forgery in the app (a URL it
  fetches for a user) can make it ask `127.0.0.1:2773` but can't add the header, so it reads
  nothing; a request that came through a proxy (`Forwarded`, `X-Forwarded-For`) is refused too, as
  AWS's agent refuses it. `/health` needs no token, so a probe can ask it, and says only its state
  and the version, never a folder, key or value.
- **Ready.** `GET /health` answers for what the agent was asked to serve: every `--prefetch` folder
  and `--write`'s, read as an app's request would be (from memory while they're kept). 200
  `{"status":"ok"}` while it answers them all and roll answers it; 200 `{"status":"degraded",
  "reason":"answering from the fallback; roll unreachable"}` (or `answering from memory; roll
  unreachable`) while it answers them all but roll gives no answer, so a supervisor or a startup
  probe neither holds nor restarts an agent that's getting through an outage, and an operator can
  alert on `degraded`; else 503 `{"error","code"}`: `refused` (roll refuses one: a 401 after
  logging in again, a 403 or a 404, never degraded, so a revoked login doesn't go on answering from
  its fallback), `unresolved` (a key in one doesn't resolve), `unavailable` (no answer from roll and
  nothing to answer from), `writing` (`--write`'s file isn't written yet), `asking` (still asking
  roll after 4 s: the check goes on, and the next probe gets what it read), `writing` too until
  every `--cert` certificate is written, and `expired` once one has ended and renewing it fails (a
  renewal that fails while the certificate on disk is valid is `degraded`, `renewing a --cert
  certificate fails; the one on disk is still valid`). With no `--prefetch`
  and no `--write`, it can't know which folders will be asked for, so it's ready while its login
  works, `degraded` while roll was unreachable at its last ask, or, when the login itself gets no
  answer, while a `--fallback` file holds folders; `login` otherwise. One check runs at a time, and
  its answer is reused for up to 5 s while no kept folder moved and roll's reachability didn't
  change: `/health` needs no token, and a folder the agent doesn't keep (unresolved, or refused) is
  read from roll by the check, so however often anything on the machine asks, roll is read for it
  at most every few seconds.
- **Logging in.** As every `roll secrets` command does: a workload identity (`ROLL_IDENTITY`) with
  the platform's OIDC token in a file it refreshes (`ROLL_OIDC_TOKEN_FILE`: Kubernetes' projected
  service account token, ECS's or EC2's web identity token, GitHub's), read again at each login; a
  VM's own identity from its metadata server, or a machine credential ("On a VM", below). The
  login renews itself a quarter of its life before it ends, and logs in again at once on a 401;
  a login that fails leaves the current one in use while it lasts. `ROLL_TOKEN` (a scoped token)
  works too, for development. An identity that's a preview's or a sandbox's reads as untrusted:
  roll decides that from the login, and the agent asks for nothing more.
- **The cache.** The first read of a folder goes to roll (`…/values?digest=1`); after that the
  agent follows the folder's digest (`…/digest?since=&wait=25`, the long poll the Kubernetes
  operator uses, which decrypts, issues and audits nothing) and reads the values again only when it
  moved, so a change reaches the agent within a second or so and an app's read is answered from
  memory. Each answered poll confirms the folder for another `--ttl` (`ROLL_CACHE_TTL`, 300 s); a
  folder roll hasn't confirmed for that long (roll unreachable) is read from roll again on its next
  request, and `--ttl 0` turns the cache off. Only no answer, or a 5xx, keeps a folder until its
  TTL: once roll refuses it (a 401 after logging in again, or a 403 or 404 on the poll or on the
  read after the digest moved: the login revoked, or no longer allowed to reveal the folder) the
  agent drops it at once, so the app's next request gets roll's refusal rather than the values. `--cache-size` (`ROLL_CACHE_SIZE`, 1000) caps the
  folders kept; past it, the one read longest ago goes. `--prefetch production:/,staging:/api`
  (`ROLL_PREFETCH`) reads folders before the agent answers. A folder with a key that doesn't
  resolve is never kept. A folder holding a dynamic credential is kept only within its leases: the
  answer says when each ends (from a server before `lease_ends`, the agent renews each lease when
  it keeps the folder, to learn it), the agent renews them at two thirds of the soonest one's life
  left (["Renewing leases"](#renewing-leases)), and stops keeping the folder when a renewal fails
  or a fifth of the soonest lease's life is left. Nothing is written to disk
  but the token file, unless `--fallback` or `--write` asks.
- **A file** (`--write FILE`, `ROLL_AGENT_WRITE`; opt-in), for an app that reads only a file: the
  agent writes its own folder (`-e`, `--path`) to `FILE` whole, dotenv (quoted as every `.env` roll
  writes, names that steer programs left out as `roll secrets mount` leaves them) or JSON
  (`--write-format`; default JSON for a `.json` name), before it starts answering, and writes it
  again each time the folder changes: a new file beside it, 0600, renamed over the old one, so a
  reader sees one or the other, never part of one. Only a read in which every key resolves is
  written; no answer from roll leaves the file as it was, and roll's refusal removes it. The values
  are in the file in the clear: put it in memory (a tmpfs, a Kubernetes `emptyDir` with `medium:
  Memory`, as [the injector](#a-kubernetes-injector) does). `/health` answers 503 (`writing`) until
  the file is written.
- **A template** (`--template FILE` with `--write OUT`, or `--render FILE=OUT`), as Vault Agent's and
  Infisical's agent's templates are used: `OUT` is `FILE` rendered instead of dotenv or JSON, and
  rendered again each time the folder changes, as above. `FILE` is read once, at start (64 KiB at
  most, UTF-8). Its tags are `{{ .KEY }}`, the value of `KEY` in the agent's own folder as it is,
  and `{{ .KEY | filter }}`, the value escaped for where it goes, filters applied left to right:
  `json` (a JSON string, quoted), `yaml` (a YAML double-quoted scalar, every control character and
  line separator escaped), `shell` (a single-quoted shell word), `dotenv` (quoted as every `.env`
  roll writes) and `base64`. `{{ range . }}…{{ end }}` repeats what's between for every key of the
  folder, sorted, where `{{ .Key }}` is the key's name and `{{ .Value }}` its value, with filters as
  anywhere: `{{ range . }}export {{ .Key }}={{ .Value | shell }}\n{{ end }}`. Inside a range those
  two are the only tags, and a range holds no range.
  **Other folders**, as Vault Agent's templates read several paths and Infisical's
  `getSecretByName` takes one: `{{ with folder "production" "/db" }}…{{ end }}` reads that folder
  (`folder "production"` alone is its `/`), and inside it `{{ .KEY }}` and `{{ range . }}` are
  that folder's: `url={{ with folder "production" "/db" }}{{ .DATABASE_URL | shell }}{{ end }}`.
  `{{ range folder "staging" "/api" }}…{{ end }}` is a range over one at once. A `with` sits at
  the top level (not in a range or another `with`). Each folder named is read as the agent's own
  login reads any folder (`…/values`, with the same reveal checks, step-up, approvals and audit),
  never by a path of its own; every one is read at start, where one roll refuses (a login that
  can't read it) or one with no keys at all (no such folder, or a typo) stops the agent naming
  it; and each is followed as the agent follows its own folder (a change rewrites the files that
  read it), and `/health` answers for it. A template names 16 folders at most, and one agent's
  files read 16 at most, its own counted. A file is written only from a read of every folder it
  names in which every key resolves; roll's refusal of any of them removes it.
  That's all of it: no conditions or functions, and nothing that reads a file or the
  environment, or runs anything, so a template can only arrange folders' values. Every `{{` opens
  a tag, and a tag that doesn't parse stops the agent at start, naming its line. A key a folder
  hasn't got (or that isn't given to this login) is an error at start, where the agent exits
  naming it and its folder, and at every render after, where that file keeps what it had and the
  agent says which key on stderr: never rendered empty. A key a tag names is rendered whatever its
  name: the template names it. A range, which names none, leaves out the names that steer programs
  (`LD_PRELOAD`, `NODE_OPTIONS`…) as the dotenv format does, and says which on stderr (again when
  they change); name one in a tag to render it. (`roll secrets render` is the one-shot `${KEY}`
  filler for a config file, with `roll://` references to other folders.)
- **Several files.** `--render FILE=OUT` repeats, with `--write` or without, up to 32 files in all
  (split at the first `=`). Every file is rendered from one read of each folder (the agent's own,
  and those the templates name), and
  each is written as `--write`'s is: atomically (a new file renamed over it), 0600 or as
  `--file-group` and `--file-mode` say, and only when what it holds changed. A file named twice, or
  named as the token file or the fallback, is refused at start. `/health` answers 503 (`writing`)
  until every file is written.
- **A command after a change** (`--on-render COMMAND`), as Vault Agent's `command` and Infisical's
  agent's `execute`: run after the agent replaced one of its files with something else (one left
  by an earlier run too), or wrote again one it removed when roll refused the folder; never for a
  file it makes at start where none was (an app starting after it reads the file anyway), and
  never when what it would write is what the file holds. A burst of changes runs it once: it waits until the files have been still for 2 s
  (at most 10 s after the burst's first change), and a command still running delays the next
  render rather than running twice at once. It runs with **no shell**: its words are split as a
  shell would (`'…'` literal, `"…"` with `\"`, `\\`, `\$`, `` \` ``, `\` escaping a character), and
  `$`, `` ` ``, `|`, `&`, `;`, `<`, `>`, `(` or `)` outside quotes are refused at start rather than
  passed on as words; write the shell yourself for one (`--on-render "sh -c 'kill -HUP \"$(cat
  /run/app.pid)\"'"`). It's given no value, in its arguments or its environment: it gets the
  agent's environment without roll's credentials (`ROLL_TOKEN`, `ROLL_AGENT_TOKEN`, every
  `ROLL_*_TOKEN_FILE` and `_KEY`, as `roll run` drops them) or what a workload identity's login
  reads (`ACTIONS_ID_TOKEN_REQUEST_TOKEN` and `_URL`, `SYSTEM_ACCESSTOKEN`, `SYSTEM_OIDCREQUESTURI`,
  `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_WEB_IDENTITY_TOKEN_FILE`
  and the `AWS_CONTAINER_*` credentials), `ROLL_RENDERED` (the files that changed,
  listed as `PATH` lists folders), no input, and its output goes nowhere. On Linux the agent is
  non-dumpable from its start, so the command can't read the agent's `/proc/<pid>/environ` or
  memory. **It still runs as the agent's user** and can do whatever that user can: read the request
  token's file (and so every value the agent serves), the files it renders, an OIDC token file, the
  user's `~/.aws`. Run the agent as a user of its own and have the command only tell the app (a
  signal, the app's own reload hook), or run what it starts as another user. The agent logs its exit
  status and how long it took, never its output, and kills it (its process group, so what it
  started too) after 30 s. **On Windows** a backslash is a path's, never an escape; a bare name is
  found with `PATHEXT` as `roll run` finds it (`reload.cmd`), but `kill` and signals don't exist
  (run a program that tells the app, or `cmd /c …` for a batch line); `ROLL_RENDERED` is separated
  by `;`; and a command that outlives its 30 s is ended alone, not what it started.
- **A certificate** (`--cert CA:NAMES=DIR`, repeatable), as Vault Agent's `pkiCert` templates and
  `step ca renew --daemon` keep one, for mTLS without cert-manager or a cron job: the agent makes an
  ECDSA P-256 key on the machine (it never leaves it, and is never logged), sends a CSR for `NAMES`
  (DNS names or IP addresses, comma-separated) to the CA's [`…/sign`](#certificates) as its own
  login, and writes `DIR/cert.pem` (the certificate), `DIR/key.pem` (the key, PKCS#8) and
  `DIR/chain.pem` (the CA's chain, `ca_chain`: the issuing CA up to the root, a client's trust
  bundle and what a server presents after its own), 0600 or as `--file-group` and `--file-mode` say (on Windows, this user's and the Administrators' only, as
  the token file). `CA` is the CA's name (finding it reads the project's CAs, so the login needs
  `read` too) or its `ca_…` id. The certificate lives the CA's default (30 days, or its `max_days`
  if shorter) or `--cert-lifetime` (`24h`; 5 minutes to the CA's longest). Everything else is the
  CA's: the names must fit its policy, which roll checks, and usages and the rest are its own. Each
  is issued before the agent answers, so `/health` is ready once every one is written; roll's
  refusal at start (no such CA, a name outside its policy, a login without `write`) stops the agent
  naming the flag, and no answer from roll leaves it to retry. It's renewed at two thirds of its
  life with a **new key** (a key lives no longer than its certificate): the life is the
  certificate's own, its notBefore to its notAfter, counted on the agent's monotonic clock from
  when it arrived, so a machine's clock that's off moves nothing (30 s after an issue at the
  soonest), and the renewals look at the wall clock too at least every 30 s, so a machine waking
  from a suspend renews at once if it slept past the time. A failed renewal leaves the files as they
  were and is tried again after 5 s, doubling to 5 minutes, while `/health` says `degraded`, then
  503 `expired` once the certificate ends; so is a certificate that has ended already by the
  machine's clock (nothing written, the error asking whether the clock is right). **The three
  change as one set**, as Kubernetes' Secret volumes do: each is written and synced in a new
  directory in `DIR` (`..cert-…`), then one symlink, `DIR/..data`, is switched to it with a rename,
  and `cert.pem`, `key.pem` and `chain.pem` are symlinks through it, so a reader (a server
  restarting, one watching the files, a crash or a full disk partway) sees the old set or the new
  one, never a key beside another key's certificate; the set before is removed after. A watcher
  sees `..data` change (watch `DIR`, not the files). On Windows, where a symlink needs a privilege,
  the three are written and synced beside their names first and then renamed in turn, so a failed
  write changes nothing; a crash between two renames is repaired by the agent's next start, which
  issues before it answers. `--on-render` runs after a renewal (never after the first issue into an
  empty directory) with `ROLL_RENDERED` naming the three. Eight at most, each counting as three files toward the
  32 of `--write` and `--render`; each needs a directory no other flag writes in.
  **Who may sign.** Give the agent's identity the CA (`--sign-ca`, ["A login kept for
  certificates"](#certificates)): `roll secrets identities add … --for-env production --action
  read --action reveal --sign-ca mesh` reads production's values and signs under `mesh`, and writes
  no value anywhere. That's the login to use: `…/sign` also takes what linking the CA takes
  (`write` on the whole project, or, for a CA that lists `environments`, `write` on the agent's own
  environment, `-e`, when the CA lists it), but `write` also writes that environment's values. The
  agent signs for its own environment (`-e`): one the CA lists, if it lists any (one it doesn't
  stops the agent at start, naming the CA's). A login that only signs can't list the CAs: name the
  CA by its `ca_…` id in `--cert` (`roll secrets cas ls` prints it).
- **Once** (`--once`), for a Kubernetes init container ([the injector's init
  mode](#a-kubernetes-injector)), a job or a batch run: the agent writes every `--write`, `--render`
  and `--cert` file from one read, says so, and exits 0; anything it can't write (roll's refusal, a
  key that doesn't resolve, a template naming a key the folder hasn't got, no answer from roll)
  exits 1, naming why, and a refused read writes nothing. It listens on no port and makes no token
  file, and nothing is kept up to date after it exits: no change followed, no certificate renewed,
  no lease renewed (a dynamic credential in a file ends at its TTL). Not with `--prefetch`,
  `--fallback`, `--token-file`, `--on-render` or `--health`.
- **Sharing with a group** (Unix). The token file the agent makes and `--write`'s file are 0600,
  for the agent's user. `--file-group GID` makes them the group's too, `0640` (`--file-mode`:
  `0600`, `0640`, `0400` or `0440`; never writable by another, never readable by everyone), for
  apps that run as other users with that group, as the containers of a Kubernetes pod with an
  `fsGroup` ([the injector](#a-kubernetes-injector) does this for a pod whose containers run as
  different users). The agent's user must be in the group. Whatever runs with the group can read
  the token, and so ask the agent for every value its login can read, as with Vault Agent
  Injector's shared files: name a group only its apps have. Group 0 is refused, and so is a group
  mode without `--file-group`. On Windows both flags are refused: the files are that user's and the
  Administrators' (as a service, `--token-reader` names who else may read the token).
- **A probe.** `roll secrets agent --health` asks the agent on `--port` for its `/health` and exits 0
  on a 200 (`ok`, or `degraded`, whose reason it prints on stderr), else 1, for an `exec` probe (a
  sidecar's startup probe): it needs no token or login.
- **Through an outage.** A folder already kept is answered from memory until its TTL. `--fallback
  FILE` (`ROLL_AGENT_FALLBACK`; opt-in) also keeps each folder's last good read in `FILE`, encrypted
  and keyed as `roll run --fallback`'s (["Running through an outage"](#running-through-an-outage):
  `ROLL_FALLBACK_KEY`, else `roll login`'s kept secret, else `ROLL_TOKEN`; a workload identity
  needs `ROLL_FALLBACK_KEY`, or the agent refuses to start), rewritten 0600 after each read in which
  every key resolved; a dynamic credential is kept with when its lease ends (as `roll run`'s, in
  each folder's `ends`), and once that's passed the file answers it as a key that doesn't resolve
  (409 `unresolved`, saying its lease ended). When roll gives no answer (a network error, a 5xx, or nothing in 10 s), a
  folder not in memory is answered from the file, and the agent says so on stderr; that includes
  an agent restarted while roll is down (a sidecar, a VM's unit), whose project lookup uses the
  file's own project too. A folder answered from the file is followed like any other, so the first
  digest roll answers confirms it or reads it again. `--write`'s file is written from the
  fallback too, and the agent is ready, `degraded`, once everything it serves is answered from
  memory or the file (["Ready"](#a-local-agent)), so an agent started in an outage starts serving.
  A refusal never falls back, and a folder roll refuses leaves the file at once (and the agent
  isn't ready); a folder older than `--fallback-max-age` (7 days) isn't answered. It's off by default because a file on disk outlives a revocation until roll is reached
  again. Not with `--install-service` yet.
- **Logs** go to stderr: a line per request without its query string (`GET /secrets/DATABASE_URL 200
  1ms`), folders that changed, lease ids and roll's error messages, never a value.

The token file is 0600, so the agent runs as the app's own user (or both get one `ROLL_AGENT_TOKEN`,
or share a group with `--file-group`). As a Kubernetes sidecar, the token file sits in a volume only
the pod's containers share, and they run as one user, or share the pod's `fsGroup`, so the app can
read it; the kubelet's `httpGet` probes come from the node and
can't reach the pod's 127.0.0.1, so probe with `exec` (`roll secrets agent --health`). [The
injector](#a-kubernetes-injector) writes all of this for a pod that asks. A systemd unit, a
sidecar's manifest and an app's read: [A VM or a server](secrets/platforms.md#a-vm-or-a-server) and
[A sidecar](secrets/platforms.md#a-sidecar).

**On Windows**, `roll secrets agent --install-service`, from an administrator's terminal, installs
the agent as a service that starts with the machine and is restarted 5 s after a failure, as the
unit above does. It runs as its own virtual account (`NT SERVICE\roll-secrets-agent`, never
LocalSystem; `--service-name` picks another name) with the flags given, and its files are in
`%ProgramData%\roll\agent`, which only the Administrators and the service may open:

- `agent-token`, the request token, readable by the service and the accounts `--token-reader`
  names (the app's: `--token-reader "IIS AppPool\shop"`), never by every user. An existing one an
  administrator made (owned by the Administrators, SYSTEM or you) is kept and its access list set
  again; one someone else made is replaced by a new token, which the command says on stderr (never
  the value), since whoever made it knows it.
- `<name>.login`, the login this command was run with: `ROLL_TOKEN`, or a workload identity's
  `ROLL_IDENTITY` and what it logs in with ("On a VM" below: `ROLL_IDENTITY_KIND=azure` and
  `ROLL_OIDC_AUDIENCE` on an Azure VM, a bootstrap token on bare metal; a `ROLL_OIDC_TOKEN_FILE`
  must be readable by the service's account). The service reads it before anything else, so its
  command line names only the project, the environment and the flags. A machine identity's
  credential is kept next to it (`<name>.machine.json`).
- `<name>.log`, the agent's stderr (which never holds a value).

By default every user may create folders in `%ProgramData%`, and owns what they make there, so a
local user could make `roll\agent` first and plant a token. Before writing anything, the command
opens `%ProgramData%\roll`, `%ProgramData%\roll\agent`, and the directories of a `--token-file`
and of the login's `ROLL_MACHINE_CREDENTIAL_FILE` (each a full path), without following a link or
junction (`trusted_dir` in `crates/roll-cli/src/sys.rs`). Any one that doesn't exist is made, owned
by the Administrators, with an access list of the Administrators and SYSTEM only (plus the service
on its own directories) and `OWNER RIGHTS` given nothing, so no owner keeps the right to change it.
Any one that exists is refused if it's a link or junction, if its owner isn't the Administrators,
SYSTEM or you, or if anyone else may add to it, remove from it, or change its owner or access
list (services' own accounts aside): "someone else made C:\ProgramData\roll\agent (…): remove it
as an administrator and run this again". Your own logins' directory, `%APPDATA%\roll`, is refused
when someone else owns it.

Installing and querying it: [Windows](secrets/platforms.md#windows). `roll secrets agent
--uninstall-service` stops it and deletes its login; the token file stays.

The service runs `roll.exe` from where it is, so install roll for the machine first (`install.ps1
-System`, `winget install --scope machine`, `scoop install -g`): a `roll.exe` in your profile is
refused, since the service's account can't read it (`crates/roll-cli/src/secrets/service.rs`; its
command line's quoting is `a_windows_service_command_line_keeps_each_argument_whole` in `sys.rs`,
and `release-cli.yml`'s `windows-check` builds it and runs
`a_directory_someone_else_owns_or_may_change_isnt_trusted_for_the_machine`, the directory checks,
on Windows; Linux CI can't).

### On a VM
A VM logs in as itself, with no long-lived token on its disk. Each platform's way, in the agent's
unit's `Environment=` (and `roll run`'s, and every `roll secrets` command's: they share the login,
`crates/roll-cli/src/secrets/vm_login.rs`). The commands for each: [A VM or a
server](secrets/platforms.md#a-vm-or-a-server).

- **AWS EC2.** `ROLL_IDENTITY=idn_…` of an AWS identity for the instance profile's role ("AWS IAM"
  below): the CLI signs a `GetCallerIdentity` with the instance's credentials from IMDSv2. Nothing
  else to set.
- **Google Compute Engine.** `ROLL_IDENTITY=idn_…` and `ROLL_IDENTITY_KIND=gcp`. Each login asks the
  metadata server for the instance's service account identity token
  (`http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/identity?audience=…&format=full`,
  with `Metadata-Flavor: Google`; `GCE_METADATA_HOST` overrides the host, as Google's libraries let
  it) and logs in with it. The identity's issuer is `https://accounts.google.com`; Google signs for
  everyone, so its subject is the service account's numeric unique id, exactly (`gcloud iam
  service-accounts describe web@acme.iam.gserviceaccount.com --format='value(uniqueId)'`). Narrow
  further with `--claim email=web@acme.iam.gserviceaccount.com`, or a `/google/compute_engine/…`
  claim (`format=full` adds the project, zone and instance).
- **Azure VM.** `ROLL_IDENTITY=idn_…` and `ROLL_IDENTITY_KIND=azure`. Each login asks the instance
  metadata service for the VM's managed identity token
  (`http://169.254.169.254/metadata/identity/oauth2/token?api-version=2018-02-01&resource=…`, with
  `Metadata: true`; `ROLL_AZURE_CLIENT_ID` picks a user-assigned identity) and logs in with it.
  Entra issues tokens only for a resource it knows: register an application with an Application ID
  URI (`api://roll-secrets`), give the identity that audience, and set `ROLL_OIDC_AUDIENCE` to it on
  the VM. The issuer is the tenant's, `https://sts.windows.net/<tenant id>/` (or
  `https://login.microsoftonline.com/<tenant id>/v2.0` when the application asks for v2 tokens), and
  every identity in the tenant shares it, so the subject is the managed identity's object id,
  exactly.
- **Bare metal and on premises: a bootstrap token.** No platform vouches for the machine, so an
  admin does, once per machine, and the machine then keeps its own short-lived credential, as
  Akeyless' Universal Identity does:
  1. A **machine identity** (`POST …/identities {name, kind: "machine", environments, actions,
     ttl_minutes?, allowed_ips?}`, `roll secrets identities add racks --machine --for-env
     production`, or the dashboard's New identity → Machine): the scope its machines' logins get.
  2. A **bootstrap token** per machine (`POST …/identities/{id}/bootstrap {minutes?,
     allowed_ips?, credential_hours?}`, `roll secrets identities bootstrap idn_…`, or the
     dashboard's Access → Workload identities → Machines; admin, made by a person): `rlbt_…`, shown once, single-use, valid for `minutes` (1–60, default 10), and from
     `allowed_ips` only if given. Hand it to the machine's provisioning (cloud-init, Ansible,
     a USB stick), never to a repository.
  3. On the machine, `ROLL_IDENTITY=idn_…` with `ROLL_BOOTSTRAP_TOKEN` (or
     `ROLL_BOOTSTRAP_TOKEN_FILE`): the first login exchanges the token
     (`POST /v1/secrets/login/bootstrap {identity, token}`) for a **machine credential** (`rlmc_…`,
     `credential_hours` long, 1–720, default 24), which the CLI keeps in
     `machine-<identity>.json` (0600, in a 0700 directory) under systemd's `$STATE_DIRECTORY`, else
     `$XDG_STATE_HOME/roll` (Windows: `%LOCALAPPDATA%\roll`, readable by you and the
     Administrators), else `~/.local/state/roll` (`ROLL_MACHINE_CREDENTIAL_FILE` names another),
     and logs in with it (`POST /v1/secrets/login {identity, machine}`). On Unix, a directory roll
     makes for it is 0700, and the file and its lock (`machine-<identity>.json.lock`) must be owned by the user
     running `roll` and writable by no one else: one that isn't is refused, naming the path and the
     fix (`chmod 600` or `chown`). Otherwise another local user could plant a credential in a shared
     directory, and the process would log in as their machine and run with their values; or plant
     the lock and stop every login. The file also names the server that made it (`api_base`): with
     `ROLL_API_URL` pointing elsewhere, the credential and its login are refused, never sent (a file
     from before this has none and gets the current server). A machine that talks to two servers
     needs a file for each.
  4. Every login after reads the file. Past half its life, the credential is replaced
     (`POST /v1/secrets/login/refresh {identity, credential}`): a new one is made, the old one is
     spent, and the file is written whole (a temporary file renamed over it). Replacing and logging
     in hold a lock on the file, so the agent and a `roll run` on one machine never present a spent
     one. A replacement (or the first exchange) that gets no answer is asked again a few times;
     still unanswered, the CLI doesn't log in with the old credential (rolld may have spent it and
     lost the answer) and fails, and the next run within two minutes retries it.

  **A spent token or credential presented again revokes the machine.** A second exchange of the
  bootstrap token, or a replaced credential used again, is a 401, and every credential of that
  machine and every token its logins got is revoked at once: whoever copied it, the thief or the
  machine, the next use of the copy ends both. The machine then needs a new bootstrap token. One
  exception is for an answer that was lost: the same exchange retried once within two minutes,
  while the credential it made is still unused, gets a new credential, and the unanswered one is
  spent instead (a third try, or the unanswered one used, ends the machine as above). The
  same token left in the environment isn't exchanged again (the file remembers its SHA-256); a new
  one there is, and replaces the file. A credential that wasn't replaced before it ended (the
  machine was off longer than `credential_hours`) needs a new bootstrap token too. The audit log has
  `identity.bootstrap`, `identity.bootstrap.exchange`, `identity.machine.refresh`,
  `identity.machine.reused` and `identity.machine.revoke`; deleting, disabling or cutting off the
  identity revokes all its machines. `GET …/identities/{id}/machines` lists them (the chain, when
  its credential was last replaced, live or revoked), and `DELETE …/machines/{chain}` revokes one,
  as the dashboard's identities page does. An identity has at most 1,000 machines at once: chains
  whose newest bootstrap token or machine credential hasn't ended yet, revoked or not (a spent one
  is kept until then, so its reuse is still caught). A machine that's revoked, or that stopped
  refreshing, frees its place when its last credential would have ended; roll forgets it a day
  after, and `POST …/identities/{id}/machines/prune` (admin, audited `identity.machine.prune`, the
  dashboard's Forget ended) forgets the ended ones at once. A project makes at most 60 bootstrap
  tokens a minute. Its
  machines' credentials and their logins' tokens don't count toward the workload token caps that
  every project's logins share (docs/permissions.md): a machine holds at most 5 live login tokens
  of its own (live now: an ended one frees its place). So `roll` keeps the login's token in the
  same 0600 file, under the same lock, and every process on the machine (`roll run`s started
  together at boot, a cron job a minute, `roll secrets agent`) reuses it until a quarter of its
  life, and at least two minutes, is left; only then does one log in again. A token the server
  refuses (revoked) isn't handed out again. The bootstrap tokens and credentials are roll-access grants (docs/permissions.md,
  "Bootstrap tokens and machine credentials"), looked up on every use, and open nothing but these
  logins. A unit that enrolls on its first start: [Bare metal and on
  premises](secrets/platforms.md#bare-metal-and-on-premises).

The Go and Python clients log in with OIDC tokens and AWS only, not yet with `gcp`, `azure` or a
machine credential.

Tests: `crates/roll-cli/tests/secrets.rs` (`the_local_agent_answers_only_requests_that_carry_its_token`,
with a change through the digest, `a_revoked_logins_local_agent_answers_a_refusal_within_one_poll`,
`the_local_agent_answers_through_an_outage_from_memory_then_from_its_fallback` (`/health` degraded, then ok, then refused),
`the_local_agent_writes_its_folder_to_a_file_and_removes_it_when_roll_refuses` (`--write` and
`--health`), `the_local_agent_on_a_gce_vm_logs_in_with_the_metadata_servers_identity_token`,
`a_bootstrap_token_becomes_a_machine_credential_kept_on_disk_and_replaced_at_half_life`); the
identity login's renewal is `relogin_tests` in `crates/roll-cli/src/secrets.rs`, which the agent
shares. Bootstrap tokens over HTTP:
`a_bootstrap_token_is_exchanged_once_and_a_spent_credential_ends_its_machine` in
`crates/rolld/tests/secrets.rs` (with the machines list and an admin's revoke);
`a_revoked_machine_holds_its_place_until_its_credential_would_have_ended` in
`crates/roll-secrets/tests/api.rs` (the cap, then forgetting the ended ones); the dashboard's
bootstrap token, shown once, in `apps/dashboard/src/components/secrets/secrets-bootstrap.test.tsx`; their chains in roll-access:
`a_spent_bootstrap_token_or_machine_credential_ends_its_chain` in `crates/roll-access/tests/access.rs`.
## Customer-managed keys
A project's data key can be wrapped once more by a KMS key in the customer's own AWS account, as
Infisical's external KMS does (`PUT …/kms {key: "arn:aws:kms:…"}`, `roll secrets kms set ARN`;
admin). Opening it then needs both roll's deployment key and the customer's key, so the customer
can make the project's values unreadable to roll at once by revoking roll's grant or disabling the
key. The values themselves aren't re-encrypted; only the data key is wrapped. A rotation of the
data key ("Rotating a project's data key") wraps the new key ring with the same customer key.
- **The key policy** grants roll's role `kms:Encrypt` and `kms:Decrypt` with the conditions
  `kms:EncryptionContext:roll = secrets` and `kms:EncryptionContext:project = prj_…`. Setting a key
  encrypts and decrypts with it first, and also tries a made-up project: a key that would wrap any
  project's data key (another customer's, which roll's role may be allowed to use) is refused, so
  no tenant can bind their project to someone else's key. Only KMS refusing the made-up project
  proves the pin: when it doesn't answer that try (a throttle, a timeout, a 5xx), the key isn't set
  and the answer is 503 ("couldn't check the key's policy"), never a key bound unchecked.
- **Format**: `kms:v1:<key>:<deployment key id>:<ciphertext>`, wrapping the data key as roll's
  deployment key seals it; the KMS encryption context is `{roll: secrets, project: <id>}`, in the
  key's own region.
- **Revocation** takes effect within a minute: an unwrapped key (still sealed by the deployment
  key) is kept in memory for 60 s, so a request doesn't wait on KMS. After that the project answers
  423 `kms_denied`, naming the key and KMS's reason, never a value (and `roll run --fallback`
  doesn't start from its file on it); a KMS that doesn't answer is 503. A refusal is remembered as
  long, so a revoked project doesn't ask KMS at every request. Requests that miss the memory
  together wait for one KMS call, not one each. Changing the wrapping (`PUT` or `DELETE …/kms`)
  always asks KMS, never the memory: a revoked key can't be swapped out.
- **Rotating the deployment key**: the id of the deployment key inside tells health which wrapped
  projects are still sealed by the previous one, and the sweeper reseals them (50 a pass), so the
  previous key is dropped only once health says `all`. A reseal KMS won't wrap leaves the project
  readable and is tried again. `DELETE …/kms` unwraps it (KMS must still answer). Every change is
  in the audit log (`project.kms`).
## AWS
Short-lived AWS credentials for each lease, as Vault's AWS engine and Infisical's dynamic secrets
give: a project registers a role in its own account (`POST …/aws-roles {name, role_arn, trust?}`,
`roll secrets aws-roles add`, the Credentials tab; admin), and three keys link to it in `dynamic`
mode (`access_key_id`, `secret_access_key`, `session_token`: one credential, so they share one
session per resolve). Each resolve assumes the role for the lease's TTL plus five minutes (15
minutes to 12 hours, within the role's own maximum). The role trusts roll one of two ways:
- **roll's issuer** (`trust: "oidc"`, the dashboard's default), as GCP and Azure work: an IAM OIDC
  identity provider for roll's issuer (`/v1/secrets/oidc`, audience `sts.amazonaws.com`), and a
  trust policy with the conditions `aud = sts.amazonaws.com` and `sub = roll-secrets:<project>`.
  A role for an app's instances instead (`roll-apps:…`, "roll's tokens for other products") pins
  the exact `sub`, environment included (`StringEquals`, never `StringLike` with `*`). Each session is `AssumeRoleWithWebIdentity` with a token roll's issuer signs for the project:
  roll holds no AWS credential at all. The issuer must be public over HTTPS
  (`ROLL_CODE_PUBLIC_URL`).
- **ExternalId** (`trust: "external_id"`, the API's default): roll's own AWS role assumes it (STS
  AssumeRole with roll's credentials) with the condition `sts:ExternalId = roll-secrets:<project>`.
- **Either way** registering a role assumes it once, and first tries a made-up project (its
  ExternalId, or a token for it): a role that takes any (another customer's that trusts roll, say)
  is refused, so no tenant can register and assume someone else's role.
- **Ending a lease** doesn't end its session early (STS can't revoke one session): it stays valid at
  AWS until it expires, the TTL plus five minutes at most. To cut every session at once, revoke the
  role's older sessions in IAM. A session can't be renewed: resolve again for a new one.
- A role keys still link to can't be deleted (409 `in_use`); deleting the project deletes its roles.
- **A new ARN or trust** (`PATCH …/aws-roles/{id}`) is proved as a new role's is, and is the role
  registered again: the caller becomes its maker (`created_by`; the audit row names both, and a
  workload identity's login is a 400), so everything that acts through it (links, syncs, public
  certificates, IAM users, Cognito rotators) does so at their rights from then on. A rename keeps the
  maker.
- **It stays in its account while keys depend on it.** An IAM user's keys and a Cognito client's
  secrets are deleted through the role, so while one is linked or a retired one waits out its grace,
  a new ARN in another AWS account is refused (409 `in_use`, naming them): AWS there wouldn't find
  them, and they'd count as deleted while they stay live. A new ARN in the same account is fine.

**IAM users' access keys**, rotated by roll as Infisical's AWS IAM rotation does, for what can't
use a role's sessions (a vendor that takes only a key pair, an old CI). A project registers an IAM
user next to one of its roles (`POST …/aws-users {name, role, user}`, `roll secrets aws-users add
NAME USER --role ROLE`, the Credentials tab; admin): roll acts as that role (one that trusts roll
by the project's ExternalId), whose policy allows `iam:ListAccessKeys`, `iam:CreateAccessKey` and
`iam:DeleteAccessKey` on the user, and registering lists the user's keys to check. It's the link kind
`aws_iam_user`, `managed` (`access_key_id` and `secret_access_key`, one credential `key`).

- **Two key slots take turns.** Each issue (linking, every `rotate_days`, `…/rotate`) creates a key,
  and the key it replaces is deleted when its grace period ends.
- **Nothing is pruned to make room.** A user that already holds two keys is refused (409 `in_use`,
  naming both): one may be in use (a key of the customer's, the previous one still in its grace).
  Rotating twice within one grace period is refused the same way.
- **One credential per user in the project**, as a Cognito app client's: every folder of the
  environment that links it shares the one key (and rotates it together), and linking it in a
  second environment is a 409 (`in_use`). Two holders would each take a slot and leave none to
  rotate into, so both rotations would be refused for good.
- A user keys still link to, or with a retired key still to delete, can't be deleted, nor a role
  that users act as. Nor can it move to a role in another AWS account (409 `in_use`): its keys are
  deleted where they were made.
- Its keys are made and deleted as the role, so they rotate only while whoever registered the role
  may still manage the project, as well as whoever registered the user.

## Where it runs

roll secrets is always on, like workspace projects: it is not a product in `ROLL_PRODUCTS`.

- On a single node, the data is SQLite at `<home>/secrets.db`.
- With the system database (`ROLL_SYSTEM_DATABASE`), it is Postgres, in the schema `secrets`. Nodes
  share it without leases: every read-then-write is one `code_sql` write transaction, and write
  closures only touch the database (audit rows are written in the same transaction; anything
  outside the database, such as revoking a credential, happens after `write` returns).
- Each background queue runs on its lease holder. A committed write wakes the worker locally
  on SQLite or through the shared Postgres listener. Workers check the durable rows at the next
  deadline and at least every 45 seconds if a wake is lost. Each item is still claimed in a write
  before its provider is called, so a change of lease holder cannot send two nodes after it.
  Expiry, scheduled rotations and other periodic maintenance run every 30 seconds.
- **To try it on one's own machine**, `rolld --eval DIR` ([Getting started](secrets/getting-started.md),
  step 0; `crates/rolld/src/eval.rs`). `DIR` is the home, made 0700. The first start writes a
  deployment key (`secrets.key`) and an operator token (`admin.token`) into it, 0600, from
  `roll_crypto::random`, and a later start reuses both. The node runs no product
  (`Products::resolve`): roll secrets and roll-access are always on and need none. Every listener
  is refused off loopback (`listen.rs`, where every socket is bound). Once the API listens, rolld
  prints its address and `export ROLL_API_URL=… ROLL_ADMIN_TOKEN=…`. The token itself goes only to a
  terminal; when stdout is anything else, the line reads it from `admin.token`. It refuses
  `ROLL_ADMIN_TOKEN`, any deployment key setting, a sealed start, `--home`, `ROLL_PRODUCTS` and the
  product switches, `ROLL_EDGE`, and a `DIR` that isn't empty and wasn't made by `--eval`.
  Without `--eval`, none of this applies.

### In several regions

The design is [roll secrets in several regions](secrets/multi-region.md): one home writes, and read
regions serve from a replica of the system database. **Phases 1 and 2 are built**: a read region
that serves metadata, and reveals audited through its own spool, and forwards everything else. All
of it is off unless `ROLL_REGION` is set: a single node and a one-region fleet get no new route,
layer, table read or background work.

- **Settings.** `ROLL_REGION` names the node's region, `ROLL_HOME_REGION` the home, and
  `ROLL_REGIONS` lists every region as `name=https://internal-url` (`http://` only to a loopback
  host: a forward carries the caller's credential). A read region needs `ROLL_SYSTEM_DATABASE`,
  pointing at its replica, which must be a physical standby (`pg_is_in_recovery()`, checked at
  start: a copy, or the home's own primary by mistake, is refused), and runs no other product
  (`ROLL_PRODUCTS` and the product switches are refused). Every region needs the deployment key.
- **What a read region serves itself**: names and metadata only (`roll_secrets::region::ROUTES`):
  environments and the project's overview, folders, folder policies, imports and exports, a
  folder's secrets and one secret's metadata, its versions, the grid, insights, the change history
  and `GET /v1/secrets/health`. Each such answer carries `X-Roll-Seq` (the beacon `seq` its replica
  had reached), `X-Roll-Stale-Ms` (how long ago the home showed the oldest `seq` the replica still
  lacks; `0` when it has them all) and `X-Roll-Region`. A local read that would have to write (a
  project's first touch, a data key resealed during a rotation) goes to the home instead.
- **Reads of values** (phase 2; `Served::Values` in the same table): a reveal, a version's value,
  `…/values` and its exports, `…/values/delta`, `…/resolve` and TOTP codes are answered from the
  replica, each only once its audit row is stored in the region's spool (below). One that would
  read a live link or issue a dynamic credential goes home as it came (the design's `LocalOrHome`:
  whether a read issues is known only as it resolves, so the replica refuses to issue and the
  layer forwards it); so does every read of values on a node whose region has no spool. A dynamic
  credential is never issued in a read region: the replica refuses before any provider is called.
- **Everything else goes to the home** as it came: digests (a live link's fingerprint comes from
  its product, which runs at the home), logins, anything that issues by its nature, every write,
  and every route of another product. The home checks
  the caller's credential again; a region decides nothing for it. The forward is signed (below),
  connects within 2 s and answers within 30 s or answers 503 `home_unreachable`, follows no
  redirect, holds at most 32 MiB of request and 64 MiB of answer, and logs no path, header or body.
  A request the region may answer itself (metadata, values) holds at most 1 MiB of body (413
  `too_large`): nothing is known of its caller yet. `/internal/` answers 404 in a read region
  (the home's are for other regions' signed hops).
- **The gate in a read region** decides what it can on the replica. What it can't decide without
  a write the replica can't make goes to the home as it came (the answer `X-Roll-Region-Read-Only`
  the layer forwards on): a decoy token's use (the home records and tells it; a made-up token
  goes the same way, so the two still answer alike), a token used from a network its record
  doesn't have yet (the home writes and tells it; once the replica has it, the region serves), an
  unusual-behaviour finding not yet told today, and anything that writes as it decides (an `ask`'s
  approval, a pass used). A read region with no spool keeps no gate row of its own, so its gate
  sends every request it decides home.
- **Fresh.** A read-region node asks the home's beacon (`GET /internal/region/beacon`, signed) every
  second and reads its replica's. The ask names each of its spool runs' last stored batch (below),
  and the answer says how far the home merged each. It serves locally while its last confirmation was asked under
  10 s ago (else 503 `region_isolated`) and its replica has every `seq` the home showed over 60 s
  ago (else 503 `region_behind`). Clients move to another region on any 5xx.
- **Signed hops.** A forward and a beacon ask carry an HMAC-SHA256 over the method, path, query, the
  client's address and the body's SHA-256, with a key derived from the deployment key (HKDF, info
  `roll-region-forward-v1`): every region holds that key already, while each region's cluster
  secret is its own. It rotates with the deployment key, in the same two steps across every region
  (a node signs with the current key and accepts the previous and next). The home refuses a hop
  that doesn't check out (401 `bad_hop`) and takes a good one's client address as the request's.
  The body's SHA-256 travels as a header the MAC covers (`x-roll-region-body`), so the home checks
  the whole signature before it reads a byte of the body: every hop header there, the sending
  region one `ROLL_REGIONS` lists, the MAC, then the timestamp within 60 s of its clock. A forged
  hop is refused unread. Only then does it read the body, hashing it as it goes and refusing one
  that isn't the body signed (401 `bad_hop`), holding at most 256 MiB of signed hops' bodies at
  once (the rest wait their turn) and answering 408 to one not read within 30 s.
  **Upgrading:** a node from before this signs no `x-roll-region-body`, and a home after it refuses
  its hops; upgrade the read regions first (a home from before ignores the header).
- **The beacon.** The home's `secrets:beacon` singleton bumps the one row of `region_beacon` every
  second. The row replicates with everything else, so a replica's copy says how far it has
  replayed, on any Postgres.

- **The spool** (`ROLL_REGION_SPOOL`, comma-separated `region=s3://bucket[/prefix][?region=…&endpoint=…]`
  or `region=file:/absolute/path`, the same line on every node; a store in the read region's own
  account). What a read region's reads would write goes there instead of the replica: roll
  secrets' audit rows and keys' last reads (`secrets/spool/<region>/<node>/<batch>`), and
  roll-access's gate rows and tokens' last uses (`access/spool/…`). A node group-commits up to 256
  rows or 50 ms into one object, put only where nothing is, one batch at a time; a node's name is
  its own plus when it started, so a restart begins a new run. A batch number is sealed once: a put
  that failed is tried again with the same bytes, so one stored after all (its answer lost) isn't
  stored twice. Each object is the batch's JSON (its
  product, region, node, number, the previous batch's SHA-256 and the rows) and an HMAC-SHA256 under
  a key derived from the deployment key (HKDF, info `audit:spool:v1`), which rotates with it as the
  hops' key does: a node seals with the current key, the home accepts the current, previous and
  next. Rows hold what the audit log holds (names, never values); an object is read at most 17 MiB
  and a row is at most 64 KiB, so nothing read back sizes an allocation.
- **Never a reveal without its audit row.** In a read region a read of values answers only once the
  batch holding its row is stored, whatever `ROLL_SECRETS_AUDIT_REQUIRED` says: the replica can't
  hold the row, so one not yet stored is a read with no record anywhere. A spool that can't be
  written (or doesn't store the batch within 10 s) refuses the read with a 503, and the client asks
  another region. Rows of reads that already answered (audit rows of metadata reads, last uses) are
  kept and tried again while the store refuses, up to 65,536 rows a node; one past that (or past
  64 KiB) is dropped and counted, and the count goes in the node's next batch, under its MAC: the
  merge reports it (`dropped`, below). Rows a node holds in memory when its process dies are lost
  uncounted (its next run is a new node); a read of values never is, as it answers only once its
  row is stored.
- **The high-water mark.** Each beacon ask carries the node's last stored batch of each run, and
  the home keeps the highest (`audit_spool_marks`, in each product's schema): a number at or below
  it that isn't in the spool is `missing`, even with no batch after it. So deleting a node's
  newest batches is seen too, unless they were stored in the second before the node's next ask.
- **Values wait for the merge.** The beacon's answer says how far the home merged each of the
  node's runs. While a batch the node stored has waited unmerged over **60 s**
  (`roll_region::spool::MERGE_MAX_LAG`), the node answers reads of values 503 `region_unmerged`
  (metadata goes on). The home merges each region every second, and the merger's singleton moves
  within roll-cluster's 10 s lease, so a healthy lag is a few seconds; 60 s is well past that and
  well inside the 5 minutes a drain allows. It isn't the values' 5 s bound (below), which is a
  revocation reaching the replica: a read's row is stored before it answers either way, and this
  bounds how long reads sit where only the region's store holds them.
- **One chain per project.** The home's `secrets:spool-merge:<region>` singleton (and
  `access:spool-merge:<region>` for roll-access's log) takes each node's batches in order every
  second, checks each one's MAC and place, and appends its rows to their projects' chains through
  the same append the home's own rows use, moving `audit_spool_cursors` in the same transaction, so a
  merge that runs again appends nothing twice. A merged row is numbered at the home, keeps the time
  of the read (`at` isn't monotone along `seq`; nothing in `verify` assumes it is) and names its
  region: the chain's v3 form hashes v1's fields, the operator flag and the region, under its own
  label, and v1 and v2 rows hash as they always did. Only the home signs digests; `roll secrets audit
  verify`, online and `--file` offline, checks v1, v2 and v3 rows together, and a `roll` from before
  v3 refuses such an export ("from a newer roll") rather than calling it `edited`. Sinks get merged
  rows from the home like any other. Merged batches are deleted after 7 days.
- **A batch that doesn't check out is never appended.** One whose MAC fails (`edited`), that names
  another place (`replayed`: another number, node, region or product), that's larger than any batch
  (`too_large`) or isn't one (`malformed`), a number missing between two that are there or at or
  below the node's high-water mark (`missing`), or one that doesn't follow the batch merged before
  it (`unlinked`) is kept in `audit_spool_breaks`, shown in `GET /v1/secrets/health` as
  `region.spool.spool_broken`, and leaves an `audit.spool_gap` row (the region's, v3) in the chain
  of each project the node's neighbouring batches touched: every project of the batch merged
  before it (a batch holds at most 256 rows, so at most 256 projects), and of the next one merged
  after it (roll-access: a `spool_gap` row in its log). A good batch that counts dropped rows is
  appended, and its rows are a gap too (`dropped`). The node's next good batch is appended after
  a break, so one bad object doesn't hide every later read. A break in a node's first batch, with
  no batch merged after it, has no project to name: it's in `spool_broken` (and roll-access's
  log) only.
- **Health.** `GET /v1/secrets/health` gains `region.spool`: in a read region the node's writer
  (`node`, `batches` stored, rows `pending`, rows `refused`, of those `dropped` (their read had
  answered), the last `error`); wherever regions
  spool, `regions` (each read region named by `ROLL_REGION_SPOOL`, or that ever merged): its
  `nodes` merged in the last 7 days and the batch each was merged up to, `merged_at` (the last merge
  that took everything it found), `error` (why the last one stopped), `waiting` (what the last merge
  that could list the spool left: `batches`, `oldest_at` (when the oldest was sealed),
  `not_current` (MACed under a key other than the current one), `unread` (not opened, so of
  unknown key and age)), `old_key_nodes` (runs still writing under an older key), `drained`,
  `waiting_on` (why it isn't) and `retired`; then `spool_broken`, and `drained_since` (the current
  key's id once every region is drained, else null; below). `last_merge` is the merging node's own.
  The merger keeps each region's state in `audit_spool_regions` (written when it changes, or once
  a minute), so every home node answers the same. Absent with one region.
- **Key rotation waits for the spools.** A batch is MACed under the key its node sealed with, and
  the home checks it with the current, previous and next keys: drop `ROLL_SECRET_KEY_PREVIOUS`
  while a batch MACed under it waits and that batch is a break (`edited`), its reads' audit rows
  never reaching the chain. So roll secrets' `"resealed": "all"` (and roll-access's reseal `all`
  in `GET /v1/access/checkup`, whose `reseal.spool` names the regions it waits on) also needs every
  read region's spool **drained** under the current key (`roll_region::drain`): its last merge ran
  under the current key, took everything it found and finished within the last 5 minutes, left
  nothing waiting, and no node of the region still writes under another key (a run whose last
  merged batch was MACed under one counts as writing for 5 minutes after that merge, unless a newer
  run of the same node merged since, as a node restarted onto the new key's does). A read-region
  node still on the old key that has written nothing for 5 minutes isn't seen (it writes no
  heartbeat): finish the rotation's second step on every region's nodes before waiting for `"all"`.
- **A region gone for good.** A read region that never merges again (its store unreachable, its
  nodes gone) is never drained, and health names it (`waiting_on`, `error`, `waiting`). The
  operator retires it: `POST /v1/secrets/regions/{region}/retire` (the operator's alone, never a
  grant's). It's refused (409) while the region's spool merged within the last 5 minutes (one that
  merges drains on its own), so a live region is never written off. It reports what wasn't merged
  as a gap: a `retired` break in `spool_broken` per node with batches known to wait (first through
  last) or merged in the last 5 minutes (from the batch after its cursor), an `audit.spool_gap`
  row where that node's batches went, and an `audit.spool_retire` row in every project's log naming
  them (roll-access: a `spool_gap` row per node and a `spool_retired` row in its log). roll-access's
  spool is checked on its own: if it merged within the last 5 minutes it's left alone, and the
  answer's `access` says so (`"retired": false` and why); retire again once it stops. The region
  then stops holding the reseal back. Merging goes on: if the region comes back, its batches merge
  then, and from its first whole merge after the retirement its own state decides again. A region
  dropped from `ROLL_REGION_SPOOL` while it held batches still holds the reseal back (its state is
  kept) until it's retired.
- **Values and revocation (phase 2's bound, until the ledger).** The design bounds revocation with
  phase 3's deny ledger; phase 2 has none, and decides every local read on the replica's grants,
  sessions and memberships. So a read region serves values only while its replica is within
  **5 s** of the home (`roll_region::VALUES_MAX_STALE`): it has every beacon `seq` the node saw more
  than 5 s ago, and the home's `seq` moved within the last 5 s; otherwise reads of values answer 503
  `region_behind` (metadata keeps phase 1's 60 s). A revocation commits before the next beat, and a
  physical replica replays in commit order, so a replica holding a later `seq` holds the
  revocation: a revoked token, ended session or removed member stops reading values in a read
  region within about 7 s of the revocation's commit (5 s, a beat and an ask) while the home
  answers, and within 10 s of the node's last confirmation when it stops answering. That's the
  design's 10 s for values, as long as the home's beacon beats; the price is availability: values
  in a region pause whenever its replica lags more than 5 s, or the beacon singleton moves.

**Phases 1 and 2's limits.**

- Reads stop 10 s into a home outage, or a cut link: there's no ledger yet (phase 3), so a node
  can't tell a dead home from being cut off while it revokes. While the home is down nothing is
  merged or signed; batches wait in the spool.
- A revocation reaches a read region's metadata with the replica (under 60 s while the home is
  alive), and its values within the 5 s above; the call that revokes answers no `everywhere` or
  `regions_by` yet (the ledger's).
- Read quotas (`ROLL_SECRETS_READS_PER_MINUTE`) count on each read-region node, in memory: a token
  may read that many a minute per node there.
- A merged roll-access row doesn't name its region (its canonical form is unchanged); its gap rows
  do, in their arguments.
- A batch missing from the end of a node's run is seen only up to the last mark the home heard:
  batches stored in the second before the node's last beacon ask (or before it died) can't be
  told from ones never written.
- Gateways' connections, live links, dynamic credentials and every other product stay at the home.

## Encryption

Values are encrypted at rest with envelope encryption:

```
ROLL_SECRET_KEY ──HKDF-SHA256(salt "roll-secrets", info "kek:v1")──▶ KEK (AES-256-GCM)
KEK seals each project's random 32-byte data key  (aad "roll-secrets:dek:<project>")
  …or, once rotated, its key ring                 (aad "roll-secrets:dek:v2:<project>")
data key encrypts every value                     (aad "roll-secrets:v1:<project>:<secret id>:<version>")
```

- **The deployment key** is `ROLL_SECRET_KEY` (at least 32 characters), or the same key wrapped by
  a key service (below) or given by a sealed start's shares ("Starting sealed"). rolld resolves it
  once, before any product starts, and hands that one key to every product that seals with it:
  roll secrets, roll apps' variables, accounts' authenticator seeds and SSO secrets, roll-access's
  audit chain and MCP Events' signing keys, the edge's certificates, roll search's cluster
  secrets, roll code's reviewer keys, chat tokens, webhooks and sandboxes, audit sinks, MCP
  Events' webhooks, the MCP gateway's upstream credentials and previews' own variables. No
  product reads `ROLL_SECRET_KEY` itself. A key shorter than 32 characters, or settings in
  conflict ("One KMS at a time"), stop rolld from starting, named. Without any key, a single node
  generates a key file at `<home>/secrets.key` (mode 0600) for roll secrets alone and logs that it
  did (roll apps and roll search keep keys of their own then, and once given the deployment key
  still open what those sealed, sealing with the deployment key only; the other products go
  without). `rolld --eval` writes a key file too, but as the deployment key ("Where it runs"). A
  node using the system database refuses to serve secrets without `ROLL_SECRET_KEY` (every route
  answers 503 and says why), because nodes must share the key.
- **The deployment key from AWS KMS.** Instead of the key itself, a node can hold it encrypted:
  `ROLL_SECRET_KEY_KMS` is the base64 `CiphertextBlob` of
  `aws kms encrypt --key-id <key> --plaintext fileb://key --encryption-context roll=secrets`.
  rolld decrypts it once at startup with the standard AWS credentials (an instance or task role on
  roll cloud), so the plaintext key is never in the environment or on disk, a stolen environment
  is useless without KMS access, and every startup is a CloudTrail event. The encryption context
  binds the ciphertext to roll secrets. Rotation works the same with `ROLL_SECRET_KEY_KMS_PREVIOUS`.
  Every KMS call ends after 10 seconds. If KMS can't decrypt it, rolld doesn't start, and says why
  with KMS's error code (never key material); health reports `"key": "kms"`.
- **The deployment key from Google Cloud KMS.** The same with a key in Cloud KMS:
  `ROLL_SECRET_KEY_GCP_KMS` holds the key's name and the ciphertext,
  `projects/<project>/locations/<location>/keyRings/<ring>/cryptoKeys/<key>:<base64 ciphertext>`,
  as `roll secrets key wrap --gcp <key name> --file key` prints it (no gcloud needed; the key is
  read from stdin without `--file`). The additional authenticated data `roll=secrets` binds the
  ciphertext to roll secrets, as AWS's encryption context does. rolld calls `cryptoKeys.decrypt`
  once at startup with Google's standard credentials: the metadata server on GCE and GKE
  (workload identity), or `GOOGLE_APPLICATION_CREDENTIALS` naming a service account's JSON key or
  an external account's (workload identity federation, Google's advice off Google Cloud: no key
  file to leak). An external account reads its subject token from a file (`credential_source.file`,
  text or a JSON field: a workload's OIDC token) or from AWS (`environment_id: aws1`: a signed
  `GetCallerIdentity`, with keys from the environment, then an EKS pod's identity
  (`AWS_CONTAINER_CREDENTIALS_FULL_URI` with `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE`, only on AWS's
  own agent: 169.254.170.23, fd00:ec2::23 or ECS's 169.254.170.2), then the ECS task role, then an
  EKS service account's web identity (IRSA: `AWS_WEB_IDENTITY_TOKEN_FILE` and `AWS_ROLE_ARN`,
  exchanged at the region's own STS with `AssumeRoleWithWebIdentity`), then the instance's
  metadata server, IMDSv2 when the file names its token URL), exchanges it at Google's STS, then,
  with `service_account_impersonation_url`, for the service account's own token. The calls go to
  Google's own hosts whatever the file says (its `token_url` isn't used, and impersonation only
  through `iamcredentials.googleapis.com`); a URL credential source isn't read. Every Cloud KMS call
  carries its integrity fields (`…Crc32c`, as Google advises): a key or ciphertext damaged on the
  way is refused, so `key wrap --gcp` never prints a setting that wouldn't open.
  rolld's account needs `roles/cloudkms.cryptoKeyDecrypter` on the key, and whoever wraps it
  `roles/cloudkms.cryptoKeyEncrypter`. Rotation works the same with
  `ROLL_SECRET_KEY_GCP_KMS_PREVIOUS`. If Cloud KMS can't decrypt it, rolld doesn't start, and says
  why with Google's status (`403 PERMISSION_DENIED`, never key material); health reports
  `"key": "gcp-kms"`.
- **The deployment key from Azure Key Vault.** The same with a key in Key Vault or a Managed HSM:
  `ROLL_SECRET_KEY_AZURE_KV` holds the key's id, with its version, and the wrapped key,
  `https://<vault>.vault.azure.net/keys/<name>/<version>:<base64url>`, as
  `roll secrets key wrap --azure https://<vault>.vault.azure.net/keys/<name> --file key` prints it
  (no az needed). On Key Vault (an RSA key) rolld calls `unwrapkey` with RSA-OAEP-256. That takes no
  associated data, so `roll=secrets` is sealed inside what's wrapped, in front of the key, and
  checked when it's unwrapped: a key wrapped for anything else doesn't open as the deployment key.
  On a Managed HSM (`https://<hsm>.managedhsm.azure.net/keys/<name>`, an AES-256 key) it calls
  `decrypt` with A256GCM, `roll=secrets` as the additional authenticated data, and the setting's
  payload is `<iv>.<tag>.<ciphertext>`. Key ids are only Azure's own vault and HSM domains (Azure
  China's and US Government's too). Credentials are Azure's standard ones: a service principal
  (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, and `AZURE_CLIENT_SECRET` or
  `AZURE_CLIENT_CERTIFICATE_PATH`, a PEM with its key), AKS workload identity
  (`AZURE_FEDERATED_TOKEN_FILE`), else the managed identity (App Service's and Container Apps'
  `IDENTITY_ENDPOINT`, else the instance metadata service; `AZURE_CLIENT_ID` picks a user-assigned
  one). rolld's identity needs the key's unwrap or decrypt permission (Key Vault Crypto Service
  Encryption User, or Managed HSM Crypto User), and whoever wraps it wrap or encrypt. Rotation
  works the same with `ROLL_SECRET_KEY_AZURE_KV_PREVIOUS`. If Azure can't unwrap it, rolld doesn't
  start, and says why with Azure's codes (`403 Forbidden (ForbiddenByRbac)`, never key material);
  health reports `"key": "azure-kv"`.
- **The deployment key from Vault Transit.** The same with a Transit key in HashiCorp Vault or
  OpenBao: `ROLL_SECRET_KEY_VAULT_TRANSIT` holds the key's API URL and Transit's ciphertext,
  `https://vault.internal:8200/v1/transit/keys/roll-deployment#vault:v1:…`, as
  `roll secrets key wrap --vault https://vault.internal:8200/v1/transit/keys/roll-deployment --file
  key` prints it (no vault CLI needed; any mount, nested too). rolld calls `<mount>/decrypt/<name>`
  once at startup. `roll=secrets` goes as `associated_data` (AEAD keys, Vault 1.15 on) and
  `context` (derived keys), and it's also sealed in front of the key and checked on decrypt, so
  it binds on a server that ignores `associated_data` too. The address is the operator's, and
  Vault usually runs on a private network, so private addresses are fine; plain http only to a
  loopback address. `VAULT_CACERT` adds a private CA and `VAULT_NAMESPACE` sets the namespace.
  Credentials: `VAULT_TOKEN`; else AppRole (`VAULT_ROLE_ID` and `VAULT_SECRET_ID`, the mount
  `VAULT_APPROLE_PATH`, default `approle`); else Kubernetes auth with the pod's service account
  token (`VAULT_KUBERNETES_ROLE`, the mount `VAULT_KUBERNETES_PATH`, default `kubernetes`). rolld's
  policy needs `update` on `<mount>/decrypt/<name>`, and whoever wraps it on `<mount>/encrypt/<name>`.
  Rotation works the same with `ROLL_SECRET_KEY_VAULT_TRANSIT_PREVIOUS` (rotating the Transit key
  itself needs nothing from roll: older versions still decrypt). If Vault can't decrypt it, rolld
  doesn't start, and says why with Vault's status and error (`403 permission denied`, never key
  material); health reports `"key": "vault-transit"`. `pnpm test:secrets --docker` runs it against a real
  OpenBao (2.7.3, dev mode): wrapping with every field roll sends, unwrapping, `associated_data`
  refusing another context, a rotated key still opening the old version's ciphertext, and
  `roll secrets key wrap --vault`.
- **The deployment key from a PKCS#11 HSM.** The same with a key that never leaves a hardware
  security module: AWS CloudHSM, Thales Luna, YubiHSM 2, or SoftHSM for trying it.
  `ROLL_SECRET_KEY_PKCS11` holds the key's RFC 7512 URI and the wrapped key,
  `pkcs11:token=<token label>;object=<key label>#aes-gcm:<iv>.<ciphertext>`, as
  `roll secrets key wrap --pkcs11 'pkcs11:token=roll;object=roll-deployment' --file key` prints it.
  rolld loads the vendor's module from `ROLL_PKCS11_MODULE` at startup (nothing PKCS#11 is linked
  into roll, so no build needs it) and logs in as the token's user with `ROLL_PKCS11_PIN` (or
  `ROLL_PKCS11_PIN_FILE`); the URI never holds a PIN. An AES key wraps with `CKM_AES_GCM`,
  `roll=secrets` as the additional authenticated data. An RSA key pair wraps with
  `CKM_RSA_PKCS_OAEP` and SHA-256 (the public key wraps, the private key unwraps); OAEP takes no
  associated data, so `roll=secrets` is sealed in front of the key and checked when it's unwrapped.
  A token whose OAEP knows only SHA-1 (SoftHSM 2.6) refuses SHA-256, and then the setting says
  `rsa-oaep-sha1:` (a FIPS build refuses that: "A FIPS build"). Make the key on the HSM with its own tools, sensitive and not extractable.
  Rotation works the same with `ROLL_SECRET_KEY_PKCS11_PREVIOUS`. If the token can't unwrap it,
  rolld doesn't start, and says why with the PKCS#11 function and return value (`C_Decrypt:
  EncryptedDataInvalid`, never key material); health reports `"key": "pkcs11"`. `roll` on
  Windows on Arm doesn't speak PKCS#11 (no bindings for it): wrap the key on another machine.
- **One KMS at a time.** rolld refuses to start with the settings of two (a `_PREVIOUS` or `_NEXT`
  counts), and names them. Moving the key to another KMS doesn't change the key: wrap the same key
  with the new one, set its setting and drop the old one's. The key shares (next section) stay the
  recovery path whatever wraps the key.
- **No setting is ignored.** Each of the three keys (current, previous, next) comes from exactly one
  setting: in the clear (`ROLL_SECRET_KEY`, `ROLL_SECRET_KEY_PREVIOUS`, `ROLL_SECRET_KEY_NEXT`) or
  wrapped by the one key service (`ROLL_SECRET_KEY_KMS`, `…_KMS_PREVIOUS`, `…_KMS_NEXT`, and the
  same for `_GCP_KMS`, `_AZURE_KV`, `_VAULT_TRANSIT` and `_PKCS11`). Mixing is fine: moving from a
  key in the clear onto a KMS and a new key at once is `ROLL_SECRET_KEY_KMS=<the new key, wrapped>`
  with `ROLL_SECRET_KEY_PREVIOUS=<the old key>`. rolld refuses to start, naming both, when one key
  is set twice (`ROLL_SECRET_KEY` beside `ROLL_SECRET_KEY_KMS`, or `ROLL_SECRET_KEY_PREVIOUS` beside
  `ROLL_SECRET_KEY_KMS_PREVIOUS`), and when a previous or next key is set without a current one.
- **Split into shares.** `roll secrets key split` and `combine` hold the deployment key as N-of-M
  shares, and rolld can start sealed and be unsealed by them, with the key never in its
  environment or on its disk (see "Splitting the deployment key" and "Starting sealed").
- **Key rotation.** Set the new key as `ROLL_SECRET_KEY` (or wrapped, as above) and the old one as
  `ROLL_SECRET_KEY_PREVIOUS`. Every product seals with the new key from then on and opens with
  either (see "The deployment key" above for the list). A roll secrets data key that opens only
  with the previous key is resealed with the new key on first use, and the sweeper reseals the
  rest in passes of 500 (50 of them customer-wrapped, which ask KMS), each claimed by one node:
  projects nobody reads and deleted projects in their recovery window too, and the issuer's and the
  digest keys' data keys. Each seal records which deployment key made it (its id), and health
  counts those, opening nothing and writing nothing: roll secrets is done with the previous key
  once `GET /v1/secrets/health` reports `"resealed": all`. A data key written before roll recorded
  the id counts as not resealed until the sweeper has opened it once. In several regions `"all"`
  also waits until every read region's spool has merged what was MACed under the previous key
  (`region.spool.drained_since`; "In several regions", "Key rotation waits for the spools"), and
  roll-access's reseal waits the same way for its spooled rows: a region gone for good is
  retired instead. roll apps, roll accounts and
  roll code reseal their own, on one sweep (`roll_keyring::reseal`): a few pages of 250 a minute,
  each page one write that replaces a value only while it's the one it read, with a cursor per
  current key, on a node that seals with the new key (one with `ROLL_SECRET_KEY_NEXT` still set
  reseals nothing). Each reports `"resealed": "all"` with the current key's id (a hash, never the
  key) once a pass under it finished that resealed nothing and opened every value (a clean
  confirming pass); before that, how many were sealed again, and `unopened`, how many no key opens.
  A request that read a sealed value before the pass reached it can write those same bytes back
  after the pass passed it, putting what only the previous key opens where that pass never looks
  again. So a pass that resealed anything is followed by another, and only a pass that moves
  nothing counts: after a rotation, when the first pass reseals what the old key sealed, `"all"`
  takes at least two passes, and a late writer gets past only by outliving the sweep's visits to
  its row in both. A pass that resealed nothing but left values no key opens stays finished
  (`unopened` says so) until a node opens with a key that may open them. Anything that writes
  back sealed bytes it read earlier does it inside the same write as the read, writes a sealed
  column only when the caller set it (roll code's webhook and review app updates), or passes the
  bytes through `Resealer::fresh` first, which on a rotating node gives them sealed with the
  current key and refuses bytes no key there opens rather than store them (a holder that keeps
  sealed bytes past a request, such as a cache or state written back whole, does that). Nodes still on the old key (a fleet restarted one
  at a time, or a blue/green replacement whose old nodes keep serving, with or without the next
  key, until they drain) seal new values with it, which a pass that already started never sees.
  So every node, rotating or not and roll code's singleton or not, writes a heartbeat each minute
  saying which key it seals with (`<product>:reseal:node:<random id>` in the product's cursor
  table), and a node counts as live for 5 minutes after its last one (`LIVE_MS`: five beats; it
  may seal until then). The heartbeat is roll-keyring's (`roll_keyring::reseal::Heartbeat`, its
  own thread): each product starts it unconditionally where it builds its sealer (roll apps'
  store, roll accounts, roll code's open) and keeps it while it runs. The sweep refuses to page on
  a rotating node where none runs; a node that isn't rotating never pages, so each product's tests
  check that one beats (a non-rotating node on the same database holds the rotated one's `"all"`
  back until its heartbeat ages). `"all"` needs a finished clean pass, every value opened and
  nothing resealed, that started after every node on another key stopped being live; a finished
  pass that started earlier waits while such a node is live, then runs again. After the last old
  node stops, `"all"` comes a little over 5 minutes later (the window, then a pass, and a
  confirming pass when that one moved anything). Only nodes that write heartbeats are seen:
  **deploy a build that has them on every node before rotating** (an older binary's writes are
  invisible to it). Heartbeats a day old are deleted:
  - **roll apps** (`crates/apps-control/src/reseal.rs`, every node): variables, every kept
    deployment's copy of its variables (what a rollback restores), registry and Git logins,
    notification and drain targets, link credentials, branch and copy sources, tokens, provenance
    keys, a template preview's passwords, a converge record's source and the SSH host key. `GET
    /v1/apps/health` (`roll apps health`).
  - **roll accounts** (`crates/roll-accounts/src/reseal.rs`, every node): authenticator seeds, SSO
    connections' client secrets and enterprise sign-ins' grants. `GET /v1/accounts`'s `reseal`, to
    the operator and admins (docs/accounts.md, "Key rotation").
  - **roll code** (`crates/code-control/src/reseal.rs`, the cluster singleton `reseal`): owners'
    reviewer keys, webhooks' and review apps' URLs and signing secrets, chat installs' bot tokens,
    people's GitHub authorizations, host connections' and remotes' tokens and webhook secrets,
    automations' webhook secrets and secrets, Linear connections' tokens and secrets, and a
    sandbox's env until its backend has it; then, on Fargate, what each sandbox starts with,
    kept in S3 (`code/sandboxes/<id>.sealed`; docs/code/agents.md, "Sandboxes"), each object
    replaced only while it's still the one read (`If-Match` on its ETag, so a start that wrote it
    meanwhile wins), after a cursor of its own, by the same clean-pass rule. `GET /v1/code`'s
    `reseal`, to the admin (docs/code/http-api.md): both passes' counts, `"all"` once each has a
    clean pass.

  - **the edge** (`crates/roll-edge/src/acme.rs`, every node with `ROLL_ACME_DIRECTORY`): the ACME
    account key, made once and never written again, at start. Its node's log says `edge: reseal`
    with `key`, `resealed` and `unopened`, a warning when no key there opens it (`deploy.sh
    diagnose` shows warnings).

  - **roll search** (`crates/search-control/src/reseal.rs`, every node; docs/search/architecture.md,
    "Key rotation"): clusters' passwords, remotes' credentials, export targets' headers and alert
    rules' webhook secrets in the catalog, on the shared sweep; and everything a cluster seals
    into its own state in object storage (watches, connector, Fleet and inference secrets, ML
    Commons credentials, notification channels and secure settings, realms, browser keys' signing
    secrets, connectors' configuration, repositories' credentials). Only the cluster's owner may
    write that state, so every load on a rotating node reseals it and records the cluster, and
    each node wakes the sleeping clusters placed on it, unbilled, a few a minute
    (`--search-reseal-wakes-per-minute`). A cluster's record counts by the heartbeats' rule too
    (made after the last node on another key stopped being live). `GET /v1/search`'s `reseal`, to
    the operator and admins: `"all"` once the catalog's pass is done and every cluster (deleted
    ones kept for restoring too) has a record that counts, with every value opened.

  - **roll previews** (`crates/roll-previews/src/store/reseal.rs`, previews' leader; docs/previews.md,
    "Credentials at rest"): rules' pasted values, previews' variables, the screenshot links' key,
    the credentials branches' products handed out (live, at earlier pushes and at restore points),
    replays' writes and assets, notes, kept sessions and flows' typed values, in pages bounded by
    bytes as well as rows (`Column::bytes`: a recording is up to 2 MiB). `GET /v1/previews/health`'s
    `reseal`, to the operator and admins.

  - **roll-access** (`crates/roll-access/src/reseal.rs`, every node): audit sinks' secrets and
    headers, MCP Events' webhook secrets, MCP tasks' results and the MCP gateway's upstream
    credentials. `GET /v1/access/checkup`'s `reseal`, to whoever sees every token.

  What isn't swept is written again on its own, or made again: the edge's certificates at renewal
  (one no key opens counts as missing, and is issued again), roll-access's audit chain head at its
  next row, and its digest and MCP Events signing keys at their scheduled rotation (90 days; made
  again at the next signing if no key opens them). So once roll secrets, apps, accounts, code,
  search, previews and roll-access all report `"resealed": "all"` with the new key's id, and the
  edge's log says `edge: reseal` with nothing unopened, drop `ROLL_SECRET_KEY_PREVIOUS`. Nothing
  roll keeps is then left that only the old key opens. One-click unsubscribe links in mail sent
  before the rotation are signed, not sealed: they stop working when the previous key goes (each
  new mail carries a new one).
- **A wrong key serves nothing.** A deployment key that opens none of the store's data keys (a
  typo, or a rotation without `ROLL_SECRET_KEY_PREVIOUS`) is refused at start: every roll secrets
  route answers 503 `wrong_key` saying so, and no digest or issuer key is made under it. Restart
  with the store's key.
- **Several nodes.** A node whose deployment keys don't include the one the store last recorded
  (one not yet restarted while others rotated, without the next key below) neither breaks nor
  replaces what the others wrote: a write that would append to an audit log the new key MACed
  fails with 503 and leaves the head as it was, and it makes no signing key of its own. Rotate a
  fleet in two steps, as the next point says, and no node is ever in that state.
- **Rotating a fleet.** Nodes restart one at a time, so for a while some have the new key and some
  the old. `ROLL_SECRET_KEY_NEXT` is a key a node opens with (and checks MACs with) but never seals
  with, so the two halves read each other's writes:
  1. On every node, add `ROLL_SECRET_KEY_NEXT=<new key>` and restart them one by one. Nothing is
     sealed with it yet.
  2. On every node, set `ROLL_SECRET_KEY=<new key>`, `ROLL_SECRET_KEY_PREVIOUS=<old key>`, and drop
     `ROLL_SECRET_KEY_NEXT`; restart them one by one. A node already moved seals with the new key,
     which the nodes not yet moved open as their next key; they seal with the old one, which the
     moved nodes open as their previous key. Audit heads MACed on either side check on both.
  3. Once the last node restarted, wait for every product's `"resealed": "all"` (about 5 minutes
     after the last node on the old key stopped, then a pass), then drop
     `ROLL_SECRET_KEY_PREVIOUS` as "Key rotation" says.

  With a key service, `_KMS_NEXT` (`_GCP_KMS_NEXT`, …) holds the next key wrapped. A sealed start
  takes no previous or next key: finish a rotation before starting sealed.
- **Values are bound to their row.** The associated data names the project, the secret's id and its
  version. A ciphertext copied to another row, project or version doesn't decrypt.
- **Rotating a project's data key.** `POST …/kms/rotate-data-key` (`roll secrets kms
  rotate-data-key`; admin) makes a new data key, which seals everything from then on; older ones
  are kept only until nothing is sealed under them, as Vault's keyring and Infisical's project keys
  rotate.
  - **The key ring.** A rotated project's `dek` is `v2:`: every data key it holds (the current one
    first, each with its id) and the fingerprint key, sealed by the deployment key as one, and
    wrapped again by the customer's key where one wraps it (the rotation asks KMS then, outside any
    write). The fingerprint key was derived from the project's first data key and stays through
    rotations, so fingerprints keep comparing (it opens nothing).
  - **Each value names its key.** A value sealed by any key but the project's first starts with two
    marker bytes and the key's id, then the nonce, ciphertext and tag. The first key's (id 0) carry
    none, as every value did before, so the old format reads as it is. The associated data doesn't
    change: still the row's.
  - **Re-encryption.** The sweeper re-encrypts everything sealed with the project's data key: values
    and their whole history, change requests' pending values, managed credentials' parts, GitHub
    App lease tokens, encryption keys' versions, value requests' keys, notify URLs, and every
    registration's keys and credentials (CAs, SSH CAs, ACME bindings, SaaS rotators, public
    certificates and their ACME accounts, rotators, databases outside roll, GitHub Apps, syncs,
    audit sinks, Snowflake, Atlas, directories, Kubernetes clusters). `data_keys.rs` lists them,
    and a test fails on a file that seals with a project's data key without being listed. One-time
    shares (sealed by the client), value requests' answers and backups (sealed to someone else's
    key) aren't under the data key. It goes in batches of 500 rows: each read, re-encrypted, then
    written in one write that also renews the node's claim on the project (a node that lost the
    claim writes nothing), up to 20,000 rows a sweep. Every row is a compare-and-swap on the
    ciphertext read, so a write in between wins, and a round that changed anything is followed by
    another. Fingerprints, versions and digests don't move, so nothing redeploys for it.
  - **Taking turns.** A sweep takes up to 20 projects, those whose last turn ended longest ago
    first, and gives each a share of its 20,000 rows (what one leaves goes to those after it), so
    one big project doesn't hold back the others. A project whose turn got nowhere is stuck: its
    ring didn't open (the customer's key was revoked or disabled mid-rotation, 423 `kms_denied`), or
    a round found nothing left to move but rows that open with no key it holds. It waits before
    its next turn, a minute doubling up to an hour, and says why: `GET …/kms` answers `stuck: {why,
    retry_at}`, and the deployment's health lists it under `rekey_stuck`. A turn that gets anywhere
    clears it. A clean round before the 10 minutes below waits for them instead of reading the
    project again every sweep.
  - **Destroying the older key.** Once a whole round finds every row under the current key, and that
    round began 10 minutes after the rotation (longer than any request holds a key ring it read),
    the ring is sealed again with the current key alone, written only if it's still what was read
    and the node still holds the claim, and the audit log says so (`project.data_key`). A row that
    opens with no key held keeps the older key (`GET …/kms` counts it as `unreadable`): nothing is
    destroyed while something it might open is left. A rotation while the last one's older key is
    still held is a 409 (`rekeying`). `GET …/kms` says how many sealed things are still under older
    keys, and health how many projects are re-encrypting.
  - **What it's for.** A data key that leaked (a memory dump, a debugger on a node) stops opening
    anything the store holds once its rotation's older key is destroyed, and no key seals an
    unbounded number of values. It doesn't reach copies of the database: a backup or snapshot from
    before the older key was destroyed holds that key too, sealed by the deployment key ("Purge and
    retention", "Database copies").
  - **Rolling it out.** A node from before rotation opens `v1:` data keys only: it refuses a `v2:`
    ring (500 for that project) and doesn't read a value that names a key, so it never seals
    anything under a key it doesn't know. It reads and writes every project nobody rotated as
    before, since new nodes seal with key 0, unmarked, until a rotation. Finish upgrading every node
    before rotating a project's data key.
- **Fingerprints.** Each version stores `fp`, the first 8 bytes of HMAC-SHA256(fingerprint key,
  value), where the fingerprint key is derived from the project's data key. The overview grid uses
  fingerprints to flag environments whose values differ, without revealing any value. They reveal
  equality inside one project only. A fingerprint is shown only to a caller who may reveal its
  key ("Tokens and permissions"): equal values have equal fingerprints, so one tests a guess.
- **Never in the clear outside a reveal.** Values never appear in logs, `Debug` output, errors,
  audit rows or change summaries. The `Value` type redacts itself in `Debug` and `Display` and is
  zeroized on drop. Error messages name keys, never values.
- **Pending values** (change requests waiting for approval) are encrypted the same way, with
  `roll-secrets:request:<request id>:<n>` as the associated data.

## Splitting the deployment key

As Vault's Shamir unseal and recovery keys: the deployment key (or a backup's secret key) is split
into shares held by different people, and any threshold of them give it back, so no one person
holds it and losing one holder doesn't lose it. Fewer than the threshold reveal nothing about the
key. It's a ceremony on an operator's machine: `roll secrets key` never talks to roll, and no
share goes to rolld, the database or a log.

```
roll secrets key split --shares 5 --threshold 3 --file key        # or the key on stdin
roll secrets key combine --out key                                 # shares on stdin, or asked for
```

- **The scheme.** Shamir's secret sharing over GF(2^8) (`crates/roll-keyshares`, with the FIPS-197
  field vectors in its tests). A share is `rlks_` and base64url of the split's random id, the
  threshold, the share's index, its bytes and a checksum. A mistyped or cut-short share, a share of
  another split (an older one, or another key's) and a share given twice are each refused by name
  (`share 2 is from a different split than share 1`). What's shared carries a check of the key, so
  shares that don't belong together give an error, never a wrong key.
- **Splitting.** `split` reads the key from `--file` (`<home>/secrets.key` on one node), else stdin,
  asked for without echo on a terminal; from KMS, `aws kms decrypt … --query Plaintext --output text
  | base64 -d | roll secrets key split …`. Surrounding whitespace isn't part of the key, as for rolld.
  It prints one share per line, or writes `roll-key-share-N-of-M` files (0600) with `--out-dir`.
- **Who holds them.** One share per person, each kept apart from the others and from the servers:
  a password manager vault of their own, or a sealed envelope in a safe. Threshold 3 of 5 tolerates
  two holders being away or gone. Record who holds which index, never a share, in the runbook.
- **Recovering.** Any threshold of the holders run `combine` on one machine, each typing or pasting
  their share when asked (nothing echoes; a bad share is refused and asked for again). The key goes
  to stdout or `--out` (0600), from where it's set as `ROLL_SECRET_KEY` (or wrapped for
  `ROLL_SECRET_KEY_KMS`, `ROLL_SECRET_KEY_GCP_KMS`, `ROLL_SECRET_KEY_AZURE_KV`,
  `ROLL_SECRET_KEY_VAULT_TRANSIT` or `ROLL_SECRET_KEY_PKCS11`) as usual: `ROLL_SECRET_KEY="$(roll secrets key combine)" rolld …`. Or
  rolld starts sealed and holders give it their shares themselves (next section).
- **Rotating.** Shares follow the key: after a rotation (see "Encryption"), split the new key and
  have holders destroy the old shares once health reports `"resealed": all` and the previous key is
  dropped. A new split has a new id, so an old share mixed into it is refused, not misread.
- **Backups without the one holder.** A backup opens only with its secret key (see "Backup and
  restore"); split that key the same way, so any threshold of holders restore it:
  `roll secrets keygen --out k && roll secrets key split --shares 5 --threshold 3 --file k --out-dir
  shares && rm k`, then at restore time `roll secrets key combine --out k` and `restore … --key k`.

### Starting sealed

As Vault's Shamir unseal: with `ROLL_SECRET_KEY_SEALED` instead of `ROLL_SECRET_KEY`, rolld starts
without the deployment key, and holders give it their shares over the API until it has a
threshold of them. The key is then only in rolld's memory: never in its environment, a file or a
log.

```
ROLL_SECRET_KEY_SEALED=3f9c0a1b2c3d4e5f:3:<key check> rolld …   # as `roll secrets key split` prints it
roll secrets unseal --status                          # sealed, 0 of 3 shares
roll secrets unseal                                   # each holder: their share, without echo
```

- **What runs while sealed.** Nothing but the unseal: no product starts, nothing is opened with the
  key, and every other route (health included, so load balancers keep the node out) answers 503
  `{"sealed": true}`. `ROLL_SECRET_KEY_SEALED` is `<split id>:<threshold>:<key check>`: naming the
  split means only its shares count, and naming the key means only its shares unseal, whoever
  posts first. It can't be set beside `ROLL_SECRET_KEY`,
  `ROLL_SECRET_KEY_KMS`, `ROLL_SECRET_KEY_GCP_KMS`, `ROLL_SECRET_KEY_AZURE_KV`,
  `ROLL_SECRET_KEY_VAULT_TRANSIT`, `ROLL_SECRET_KEY_PKCS11` or their
  `_PREVIOUS` and `_NEXT` (nor `ROLL_SECRET_KEY_PREVIOUS` or `_NEXT`): finish a rotation (health
  reports `"resealed": all`, as roll apps', accounts' and code's do, and the other products' data
  is written again: "Encryption", "Key rotation") before starting sealed, and split the new key.
- **Unsealing.** `POST /v1/secrets/unseal {"share": "rlks_…"}` takes one share and answers the
  progress, `{"sealed": true, "have": 1, "need": 3}`; `GET` answers the same without a share. No
  answer or log carries a share. `roll secrets unseal` reads the share without echo on a terminal
  (else a line on stdin) and posts it; `--status` only asks. A mistyped or damaged share is
  refused, and the others stay. A share of another split drops every share given so far, and so
  does a threshold whose shares don't combine or whose key isn't the store's: the holders start
  over, and the log says why (never with a share).
- **The key is checked against the setting and the store.** The key check is the first 32 hex
  characters of SHA-256(`roll-secrets:unseal:v1` ‖ the key), which reveals nothing of the key, and
  the combined key must give it. roll secrets also records the key's check in the store (with its
  12-hex-character id, the one customer-wrapped keys already carry) each time it opens with a key
  that opens its data, and a rotation moves it on. The combined key must have the check recorded,
  or open a project's data key, whatever form the setting has. An id alone is never enough: the
  id is 48 bits, and finding another key with a given id is within reach of anyone who reads it
  (from the store, a backup or a customer-wrapped key), so shares forged for such a key would
  otherwise unseal the node with a key of their maker's choosing. A store with nothing else to
  check against (a new one, or one that recorded only an id and whose data keys are all
  customer-wrapped) has only the setting's check, and that's what it's for: shares that combine
  into any key at all can be made from the split's id and threshold alone, both in the setting
  and in every share, so without it whoever posted a threshold first would choose the key.
- **A setting from before the key check.** `roll secrets key split` printed `<split id>:<threshold>`
  until December 2026, and rolld still takes it where the store can check the key itself: it
  recorded the key's check (every store does each time it opens, from this version on), or a
  project's data key opens with it. Existing nodes unseal as they did, with the same shares. Where
  it can't (a new store, or one that recorded only the key's id, from before checks were recorded,
  and has no data key sealed by the deployment key), it unseals nothing: the last share is
  answered 409, every share is dropped, and it isn't counted as a failure. To move to the new form,
  unseal once as before: rolld logs the full setting with the check
  (`roll_secret_key_sealed=<split id>:<threshold>:<key check>`; the check names the key, it reveals
  nothing of it), so set that and restart, one node at a time. Or compute it on a machine where
  the holders combine the key: `roll secrets key combine | roll secrets key split …` gives a new
  split and its full setting (hand out its shares, and have holders destroy the old ones). A store
  answering 409 needs one of those, or one start with `ROLL_SECRET_KEY`, which records the check.
- **Who may unseal.** The route needs no token (it's public in rolld's gate): before the key exists
  there's nothing to authenticate against, so the shares are the credential, as in Vault. One
  address may post 10 shares a minute; a split may fail 5 times an hour (failures are kept in the
  store, so a restart doesn't clear them, and every node of a fleet counts them together), and
  then answers 429 with `Retry-After`. Shares given wait 10 minutes at most, in memory only, and
  are zeroized when dropped. A sealed node's API is still only reachable where its address is
  (the edge's public listeners don't start until it's unsealed): give holders that address, not a
  public one.
- **Then.** Every product starts as it does with `ROLL_SECRET_KEY`, given the key in memory: roll
  secrets (health reports `"key": "shares"`), and the products that seal with it, roll apps'
  variables, roll search's cluster secrets, the edge's certificates, the audit log's sinks, roll
  code's reviewer keys, chat tokens and sandboxes, and accounts' authenticator seeds. The API keeps
  its port throughout: connections made while the products start wait for them.
- **A fleet.** Each node unseals on its own, as Vault's do: `roll secrets unseal --node
  http://10.0.1.5:7070 --node http://10.0.1.6:7070 …` gives one holder's share to every node at
  once. Unsealed nodes don't pass the key to sealed ones: whatever authenticated that hand-off (the
  cluster secret, in every node's environment) would then be worth the key itself.
- **A restart starts sealed again.** Nothing of the key or the shares outlives the process, so
  every restart (a deploy, a crash, a rolling upgrade, one node at a time) needs a threshold of
  holders again. Where that's too much for routine restarts, a KMS (`ROLL_SECRET_KEY_KMS`,
  `ROLL_SECRET_KEY_GCP_KMS`, `ROLL_SECRET_KEY_AZURE_KV`, `ROLL_SECRET_KEY_VAULT_TRANSIT`, `ROLL_SECRET_KEY_PKCS11`) is the unattended choice, with the shares
  kept for recovery.
- **Beyond AWS KMS, and FIPS (decided 2026-12-02; the wrappers built, the FIPS build next).** AWS
  KMS, Google Cloud KMS, Azure Key Vault, PKCS#11 HSMs and Vault Transit are the outside roots of
  trust today. These come next, in this order:
  - **One wrapper interface for the deployment key** (built: `crates/roll-secrets-wrap`). AWS KMS
    is one implementation of it, and Google Cloud KMS (`ROLL_SECRET_KEY_GCP_KMS`, built) another.
    Then Azure Key Vault (built: `ROLL_SECRET_KEY_AZURE_KV`, Managed HSM where the customer has
    it), so a deployment on any of the three clouds keeps its key in its own cloud. Then PKCS#11 (AWS CloudHSM, Thales Luna,
    YubiHSM), for a key that never leaves FIPS 140-3 Level 3 hardware (built: `ROLL_SECRET_KEY_PKCS11`). Then Vault/OpenBao
    Transit, for teams moving from Vault (built ahead of PKCS#11: `ROLL_SECRET_KEY_VAULT_TRANSIT`).
  - **One wrapper at a time,** with `_PREVIOUS` for rotation (built: rolld refuses to start with
    two). The key shares stay the recovery path whatever wraps the key.
  - **A FIPS build** (`--features fips`) of `rolld` and `roll`. All their cryptography goes through
    aws-lc-rs's FIPS 140-3 validated module (AES-256-GCM, HKDF-SHA256, SHA-2, HMAC, ECDSA P-256),
    and TLS goes through rustls on that module. What the module can't do is refused, never done
    another way. X25519 sealed resolves, for example, use a P-256 ECDH box in a FIPS build
    (`roll-seal-v2-p256`, "Sealed boxes"), and the six clients make P-256 keys when asked. (Built:
    step 1, TLS, roll secrets' own keys and the startup check; then the sealed box; then step 2,
    every other product's cryptography through roll-crypto. See "A FIPS build" below for what's
    decided and what's left.)
  - **Why this order:** customers ask first for their own cloud's KMS (Infisical, Doppler and 1Password
    each offer AWS, GCP and Azure), then for HSM custody when an audit asks for it. A FIPS build is
    a packaging choice that changes no format for anyone who doesn't use it.

### A FIPS build

`--features fips` on rolld and roll (`cargo build --release -p rolld -p roll-cli --features
rolld/fips,roll-cli/fips`) builds aws-lc's FIPS 140-3 module (aws-lc-fips-sys) and puts this on it:

- **TLS.** Every TLS config rolld and roll make or take gets its provider from
  `crates/roll-tls`: each caller's own (ring, or aws-lc-rs) in an ordinary build, rustls' FIPS
  provider in a FIPS build. Cargo turns roll-tls's `fips` on across the whole build, so no product
  can stay behind, and a test in roll-tls fails on any TLS config that makes its own provider. The
  FIPS provider is also the process's default, which reqwest, tungstenite and the MySQL and SQL
  Server links take theirs from.
- **roll secrets' own keys.** The deployment key's derivations (HKDF-SHA256), the key-encryption
  key and the data keys (AES-256-GCM, its nonce made inside the module, as FIPS 140-3 requires),
  values, fingerprints and the audit head's MAC (HMAC-SHA256) go through the module. It's the same
  algorithms and layout as an ordinary build: either opens the other's data, and a test opens an
  ordinary build's vectors in both.
- **Transit's RSA and ECDSA keys** (`rsa-2048`, `rsa-3072`, `rsa-4096`, `ecdsa-p256`: "Encryption
  keys") are made, sign, verify and encrypt (RSA-OAEP) on aws-lc in every build, so in a FIPS build
  on the module: RSA key generation at 2048, 3072 and 4096 bits, PKCS#1 v1.5 and PSS over SHA-256,
  SHA-384 and SHA-512, OAEP with SHA-256, and ECDSA P-256 with SHA-256 are all approved there, and
  none of these key types is refused. (An AES key's Ed25519 signatures are on the module too:
  Decided 3.)
- **Sealed boxes** ("Sealed boxes"): only `roll-seal-v2-p256`, ECDH P-256, HKDF-SHA256 and
  AES-256-GCM on the module (crates/roll-seal's `fips`, which rolld's and roll's `fips` turn on;
  Cargo unifies it, so agent-proto's sealing in rolld's relay is FIPS too). An X25519 key is
  refused wherever one is given, saying to use a P-256 key: a resolve's `seal_to`, a backup's or a
  schedule's recipient, a sync's, a CI runner's claim, a daemon's or pool host's seal key when the
  relay seals to it; so is a `roll-seal-v1` box, and `roll secrets keygen` makes a P-256 key. What
  was sealed to an X25519 key before (a secret request still open from an ordinary build) doesn't
  open in a FIPS build: ask again. agent-host isn't a FIPS build target: it opens both and, with
  `[seal] p256`, holds a P-256 key a FIPS relay can seal to.
- **The startup check.** rolld (and roll) installs the FIPS provider before anything else and
  refuses to start unless aws-lc's module is in FIPS mode (its power-on self-tests passed) and the
  process's TLS provider is FIPS end to end. `GET /v1/secrets/health` then answers `"fips": true`
  (`false` in an ordinary build).
- **PKCS#11 without SHA-1.** A token whose RSA-OAEP knows only SHA-1 (SoftHSM 2.6) gets
  `rsa-oaep-sha1:` in an ordinary build; a FIPS build refuses to wrap with it (naming the token's
  limitation) and refuses an `rsa-oaep-sha1:` setting at startup. Wrap the key again with an AES key,
  or an RSA key on a token whose OAEP does SHA-256.
- **Building it** needs CMake, Go and a C compiler; an ordinary build needs none of them and never
  builds the module. CI builds the ordinary build only; the FIPS build is gated locally (Go from
  the `golang:1.25` image).

- **Everything else's cryptography** (step 2) goes through one crate, `crates/roll-crypto`. It was
  chosen over a feature in each of the 40-odd crates: there's one place to read, and its `fips`
  feature unifies across the build like roll-tls's (roll-tls's `fips` turns it on), so no product
  can stay behind. In an ordinary build each primitive is the crate roll always used, unchanged, so
  an ordinary build writes byte for byte what it wrote before. In a FIPS build the same calls go to
  aws-lc-rs on the module:
  - `sha2` and `hmac`: `roll_crypto::sha2` and `roll_crypto::hmac` keep RustCrypto's `Digest` and
    `Mac` traits on the module's SHA-2 and HMAC, so every caller reads the same.
  - ring (signatures, HMAC, digests, AEAD, randomness): `roll_crypto::ring` is ring in an ordinary
    build and aws-lc-rs, which mirrors ring's API, in a FIPS build.
  - HKDF-SHA256, PBKDF2 (Kafka's and MongoDB's SCRAM, Elasticsearch's password hashes),
    AES-256-GCM (every product's sealed values: roll apps, roll code's provider keys, roll accounts'
    TOTP seeds, the edge's certificates, roll search, S3's session tokens and local SSE-C,
    the CLI's fallback files and shares), ECDSA P-256 (roll apps' provenance, cosign checks and
    visitors' tokens), Ed25519, and RSA keys roll makes (its OIDC issuer, Snowflake key pairs:
    parsing and encoding them stays `rsa`'s, which does no cryptography with them).
  - jsonwebtoken: its aws-lc provider (feature `aws_lc_rs`), installed at startup.
  - Randomness: `roll_crypto::random` is the system's in an ordinary build and the module's DRBG in
    a FIPS build. Everything roll secrets makes takes it: data, transit and SSH CA keys, seeds,
    nonces, tokens and names. That covers roll-secrets, the key shares, rolld's and the CLI's
    secrets code, TOTP seeds and roll apps' SSH host key. So does every `rlt_` grant secret
    (roll-auth's `new_secret`: roll secrets' project tokens and workload logins, roll apps'
    tokens, the model gateway's client keys) and the rest of roll-access (device codes), roll
    accounts (sessions, codes, invites), roll code (`rlc_` and `rlm_` tokens, webhook and review
    app secrets, chat and host connections' secrets, agents' grants), roll packages (registry
    tokens), roll previews (access tokens, the signing key, the replay asset key), all of S3's
    store (session tokens' master keys and the AES-256-GCM nonce in each token's header, access
    keys, local SSE salts, the API key and the key sealing replication targets' secrets), roll
    Postgres's control plane (roles' passwords, decoy roles' salts), roll MCP (hooks' `whsec_`
    secrets, stdio bridges' bearers), Redis's `ACL GENPASS`, the queue's password salts and SCRAM
    nonces, the CLI (the fallback file's salt, login's PKCE verifier and state, generated
    variables, environments' access tokens), the model gateway's OAuth `state` values and PKCE
    verifiers for subscription sign-ins, and roll search's REST layer (`crates/search-es`: access
    and refresh tokens, API keys' and service tokens' secrets, browser keys' signing secrets,
    password and secret salts, and the async search, scroll and point-in-time ids that are all
    that names a search someone left open). Those crates take it for their identifiers too. The seal's v2 (P-256) draws from aws-lc itself, and its v1 (X25519)
    isn't in a FIPS build. A roll-crypto test (`secrets_randomness_through_roll_crypto`) fails on
    any other source of randomness in those crates and files.

    What still takes the system's randomness outside the module protects nothing: identifiers
    (the model gateway's client ids and the device ids its subscriptions present; roll search's
    index, cluster and node UUIDs and the ids of documents indexed without one) and roll search's
    sampling, seeds and jitter (ES|QL's `SAMPLE`, `random_score`, PPL's `rand()`, schedulers'
    delays). The test names each of roll search's files that keeps it, and why
    (`SEARCH_NOT_SECRETS`); every other file of `crates/search-es/src` is checked.
  - rcgen and instant-acme (certificates' keys and signatures, ACME accounts) use aws-lc, which
    both prefer when they have it. A passkey's attestation chain is checked with the FIPS
    provider's algorithms.
  - The AWS SDK's TLS: its connector takes rustls' aws-lc provider and cuts it to its own list of
    suites. With rustls' `fips` on (unified across the build), that provider is the FIPS one, whose
    suites and key exchanges are only the module's approved ones, so the SDK's list is too. A
    roll-tls test checks it.

  roll-crypto's tests check the moved primitives against the standards' known answers and that a
  FIPS build's types are the module's; roll-tls's test checks the AWS SDK's provider.

**Decided** (2026-12-09; the user asked for what's best for the project):
1. **MD5 and SHA-1 only where they protect nothing.** `roll_crypto::legacy` is the one place roll
   uses them, and every use names why. A FIPS build keeps the uses that aren't security
   (`legacy::Use`): S3's `Content-MD5`, ETags and checksums (`x-amz-checksum-sha1`, BitTorrent
   pieces), git object ids, Redis scripts' SHA-1 and `DEBUG DIGEST`, Painless, ES|QL and ingest
   processors' `md5`/`sha1`, CQL's name-based UUIDs and statement ids, STOMP's destination hashing,
   and identifiers a protocol makes of a key or certificate (IAM's SSH key fingerprints, `x5t`,
   OCSP's CertID, AWS's SAML `namequalifier`). It never uses them for anything that protects data
   (`legacy::Protects`), and refuses those, saying why:
   - S3's signature version 2 (HMAC-SHA1): sign with SigV4.
   - TOTP over HMAC-SHA1: a FIPS build makes SHA-256 seeds (`algorithm=SHA256`) for roll accounts'
     authenticator apps and IAM's virtual MFA devices, kept with their algorithm. A seed an
     ordinary build made is SHA-1, so its person signs in with a recovery code and sets the app up
     again. A roll secrets TOTP secret with `algorithm=SHA1` is refused.
   - SAML responses signed with RSA-SHA1 or with SHA-1 digests.
   - MD5-crypt (`$1$`) password hashes in roll nosql, and CQL's `mask_hash` with MD2, MD5 or SHA-1.

   A test (`md5_and_sha1_only_through_legacy`) fails on MD5 or SHA-1 anywhere else in the crates.
2. **Passwords: PBKDF2 in a FIPS build.** `roll_crypto::password` hashes new passwords with
   PBKDF2-HMAC-SHA256 at 600,000 iterations (OWASP's Password Storage Cheat Sheet) and a 16-byte
   salt (`$pbkdf2-sha256$i=600000,l=32$…`); an ordinary build keeps argon2id, unchanged. Both
   builds verify both kinds, so neither locks out what the other wrote. At the next successful
   sign-in, a FIPS build moves an argon2id hash to PBKDF2: an IAM user's console password, and a
   roll apps environment's password (that environment's other visitors sign in again once, as
   after a new password). roll accounts' email codes are used once, so nothing is moved there.
   Secrets shorter than 14 bytes (a six-digit code) are hashed the same way, though SP 800-132's
   approval starts at 14. No password or hash is logged or echoed.
3. **Ed25519 stays** (FIPS 186-5 approves it). aws-lc's FIPS 3.0 module has it inside its
   boundary (`crypto/fipsmodule/curve25519`, with its service indicator and self-test), so in a
   FIPS build roll-access's (the audit chain, the events key) and roll secrets' (the audit key,
   SSH CAs) sign and verify on the module. Ed25519 is deterministic, so the signatures are the
   same.
4. **The sealed box: a P-256 ECDH box in all six clients at once.** Built as its own step
   (`roll-seal-v2-p256`: "Sealed boxes" above).

**Left** (each with why):
- **agent-host** isn't a FIPS build target: it opens both sealed boxes ("Sealed boxes" above).
- **SigV4a** (s3-proto, s3-server): its key is derived from the secret with P-256 scalar arithmetic
  and its key types run through s3-proto's API, so its ECDSA stays `p256`'s for now.
- **Nonces a format fixes.** S3's session tokens (the nonce is inside the header, which is the
  associated data) and local SSE-C chunks (a counter under each segment's own key) are sealed in
  the module, but outside its approved GCM, which wants the module to make the nonce (IG C.H).
  Changing either format is a later step.
- **Formats other products' clients write**: bcrypt (a Cassandra link's roles in roll secrets,
  roll search's users, roll nosql's roles), SHA-crypt (roll nosql) and BLAKE2b (OpenSearch's
  masked fields) aren't approved algorithms, and refusing them would break those products'
  clients and stored users.
- **SHA-512/224 and SHA-3** (CQL's `mask_hash`, roll nosql's own SHA-3): aws-lc-rs has no
  SHA-512/224, and the SHA-3 is roll nosql's own.
- **GitHub's Actions secrets** take only libsodium's sealed box (X25519, XSalsa20-Poly1305), which
  the module doesn't have: a FIPS build refuses to set them.

## Model

```
project (a workspace project, prj_…)
└─ environment (env_…)  slug, name, position, kind: standard | ephemeral
   ├─ base: another environment (ephemeral environments only)
   ├─ policy: protected, approvals, approvers
   └─ folder "/", "/api", "/api/stripe"
      ├─ imports: [{environment, path}]
      └─ secret (sec_…)  key, value, comment, tags, type (shared | personal), link
         └─ version 1, 2, 3 … (each made by a change)
```

### Environments

A project starts with `development`, `staging` and `production`, in that order, the first time
anything touches its secrets; `production` starts protected with `approvals: 0` (see "Protected
environments and approvals"). Teams add, rename, reorder and delete their own environments.

- **Slug**: 1–32 characters of `[a-z0-9-]`, not starting or ending with `-`, unique in the project.
  References, the CLI and the URLs use the slug. **Renaming** an environment's slug rewrites every
  reference to it in the project (`${staging.X}` becomes `${qa.X}`) in the same transaction, as one
  change per environment that had a reference, so nothing breaks. Rules name environments by slug
  too (a member's or group's role limited to some environments, a token's rule, an identity), and
  they live in roll-access and the workspace, which a rename can't rewrite in its transaction: a
  rename onto `staging` would hand everything that names `staging` the renamed environment, and
  one away from it leaves those rules for whatever takes the name next. So a rename is a standing
  admin's own call, of both slugs, from their signed-in session or the operator's token (D16: an
  elevated admin's session gets 403; any other token, or a call through roll's MCP server even on
  the admin's own session, 403 `needs_session`), and it's refused (409
  `confirm_required`, naming up to five of them) while anything names the old or the new slug,
  until it's changed or the rename is confirmed with `?confirm=<new slug>`. People's notifications
  of the environment's events ("Being told") follow the rename in the same write. A name, an expiry or a
  max age is any admin's, as before.
- **Name**: what the dashboard shows, 1–48 characters.
- **Position**: the order of the dashboard's columns and of promotion (dev → staging → prod).
- **Delete** of a standard environment keeps its folders, secrets, versions, changes and requests
  for the recovery window, read by nobody, and revokes what it issued at once (see "When a secret,
  an environment or the project goes"). It takes `?confirm=<slug>` when the environment is
  protected or anything else reads it (409 `confirm_required`, naming every value that references
  it, every folder, here or in another project, that imports from it, and the services, sandboxes,
  syncs, identities and tokens that read it); a protected one whose
  policy asks for approvals is deleted through a change request. `GET …/environments/{env}/deletion`
  says all that before anyone asks. An ephemeral environment goes at once. The last standard
  environment can't be deleted, nor one an ephemeral environment is based on.

### Ephemeral environments (previews)

roll previews (docs/previews.md) makes one environment per change or pull request. An **ephemeral**
environment is a first-class kind, built to be cheap:

- It has a **base** (a standard environment, e.g. `staging`). It stores only its overrides: a key it
  doesn't set is read from the base, at the same path, at read time, except one tagged `no-inherit`
  ("Keys kept to their environment"). Creating one copies nothing, so
  creating or deleting hundreds is a few rows each.
- It carries **labels** (`{"change": "chg_42", "pr": "117"}`, keys and values of `[a-z0-9_.-]`, up
  to 16) and an optional **expiry**. It is deleted when it expires (its leases are revoked first),
  and `DELETE …/environments?label=pr=117` deletes every environment with that label in one call.
- One call creates the environment together with its first secrets and links. roll previews
  writes its branched resources' addresses (the preview's Postgres branch, its Redis branch) as
  plain values: a branch is the preview's own resource, not a link to a parent on the canvas.
- **Links to what the preview branched aren't followed.** An ephemeral environment carries
  **branches**, `[{kind, parent}]`: the resources its preview branched (`{"kind": "postgres",
  "parent": "pg_staging"}`). A key it reads, from its base or anywhere else (a reference, an import),
  whose link names `(kind, ref)` with `ref` a branch's `parent` never resolves there: roll secrets
  doesn't ask the product, issues nothing, takes no lease and decrypts no managed credential, in
  any mode (`live`, `managed`, `dynamic`, a role's fields too). The key is left out of the values
  and named in the answer's `followed`, `[{name, kind, parent, field}]` (`field`: the provider
  field it's linked to, `url`, `password`, `role_url`…), and roll previews sets each from its
  branch by field, blanking one its branch has no value for. So a preview's code, a fork's
  included, never gets staging's database password through the base. A value of the
  environment's own that references a followed key doesn't resolve either (a problem). This holds
  for every read that returns values or tells of them (`…/values` and its formats, `…/resolve`
  sealed or not, a key's reveal, a sync, roll apps' resolve, `…/digest` and the watches, caches,
  External Secrets Operator, the operator and the CSI provider that read through these): a
  followed key's part of the digest is fixed, so its parent rotating moves nothing and isn't
  asked. Ensure sets the list with `branches`: given, it replaces the list; absent, it keeps it. A
  standard environment refuses it (400). Only roll previews changes it (the operator, as its
  adapter calls the API, or its in-process consumer `roll:previews`; 403 `forbidden` otherwise):
  an added entry changes what previews must fill, and a removed one would hand the preview's code
  the parent's values. An ensure that gives the same list, or none, needs nothing more. A backup keeps the list, and a
  restore that can't set it doesn't restore the environment.
- It is hidden from the overview grid's columns (the grid shows a "Previews" count instead), is
  never a promotion target, and can't be protected. Its slug is any free slug (`pr-117`).
- **Ensuring one** is a single idempotent call, `PUT …/environments/{env}` with what it should be
  (`{base?, kind?, name?, labels?, expires_at? | ttl_minutes?, trusted?, path?, secrets?: Op[],
  replace?, branches?}`). If the environment is missing, it's created (201). Otherwise its labels,
  expiry, name and branches are brought to what's given, and `secrets` are applied to its own keys at `path` as one
  change, with `replace` also deleting the folder's other own keys (never a linked or personal
  one). An unchanged value is no change, so ensuring what's there records nothing (`change: null`).
  Its kind, base and trust aren't changed in place: 409 `mismatch`, delete it and ensure it again.
  previews' reconcile loop and apps' environments are each one call.
- It is **untrusted** unless made with `"trusted": true` (which needs `admin` on its base): it
  runs a change's code, so reading it never reaches a protected environment (its base, an import, a
  reference), whoever reads it. A preview of a same-repo change in a project that allows it is made
  trusted; a fork's never is. `Environment.trusted` says which.

#### For roll previews: branches and `followed`

Each converge's ensure names what the preview branched, from the base's links (`ref` is the
parent's id as the link names it):

```json
PUT /v1/secrets/projects/prj_1/environments/pv-42
{
  "base": "staging",
  "labels": { "preview": "pv-42" },
  "ttl_minutes": 1440,
  "trusted": false,
  "secrets": [{ "op": "set", "key": "DATABASE_URL", "value": "postgres://…pv-42…" }],
  "replace": true,
  "branches": [
    { "kind": "postgres", "parent": "pg_staging" },
    { "kind": "bucket", "parent": "assets" }
  ]
}
```

A resolve then leaves every key linked to those parents out of `values` (none of them was read or
issued) and names it:

```json
POST /v1/secrets/projects/prj_1/environments/pv-42/resolve
{ "path": "/", "consumer": "preview:pv-42/web", "untrusted": true, "dynamic": false }

{
  "values": { "API_URL": "https://staging.example.com", "DATABASE_URL": "postgres://…pv-42…" },
  "problems": [],
  "leases": [],
  "dynamic": [],
  "linked": [],
  "withheld": [],
  "sensitive": [],
  "followed": [
    { "name": "PGHOST", "kind": "postgres", "parent": "pg_staging", "field": "host" },
    { "name": "PGPASSWORD", "kind": "postgres", "parent": "pg_staging", "field": "password" },
    { "name": "S3_SECRET", "kind": "bucket", "parent": "assets", "field": "secret_access_key" }
  ]
}
```

Previews sets each `name` from its branch's `field` (blank where the branch has none). A sealed
resolve carries the same `followed` beside the box, in the clear. An own key (`DATABASE_URL`
above) wins over the base's as always, so a key previews already writes isn't followed.

### Folders

A path is `/` or `/` followed by 1–8 segments of 1–64 characters of `[A-Za-z0-9_-]`, joined by `/`.
Folders exist explicitly (they can be empty). Writing a secret creates the folders on its path.
Deleting a folder deletes what is under it, as one change.

roll apps owns `/services/<service id>` in every environment: each service's own variables live
there (docs/apps/README.md, "roll secrets as the env store"), and a service's deploy reads `/` and
that folder only. Don't make folders under `/services` by hand; a key put in a service's folder
is that service's variable. Deleting the service keeps its folder while it can be restored (48
hours); the folder goes at purge, in every environment, as the person who deleted the service
(the one who deletes it for good, for Delete now), with their rights then, and its syncs pause.
One they may not delete stays, and roll apps says why.

### Secrets

- **Key**: `[A-Za-z_][A-Za-z0-9_]*`, at most 256 characters, unique per environment, path and
  owner. Keys are case-sensitive, like environment variables.
- **Value**: UTF-8, at most 64 KiB (multi-line values such as PEM keys are fine).
- **Comment**: at most 1,000 characters. **Tags**: at most 16, each 1–32 characters of
  `[a-z0-9-]`.
- **Type**: `shared` (everyone with access reads it) or `personal`. A personal value is an override
  that belongs to one person (their `usr_…`): when they read the environment as themselves,
  their personal value replaces the shared one. "As themselves" is their session, or a client
  they signed in themselves (a consented `rlo_…` connection, docs/permissions.md, "Principals":
  the CLI after `roll login`, an MCP client they connected on the consent screen), so `roll run`, `roll secrets export` and a reveal on their laptop read what the
  dashboard shows them, and `roll secrets set KEY=v --personal` sets one. No other caller ever
  sees a personal value: not another admin's session (every admin's session acts as the operator
  account, but each one's personal values are that person's own), not the deployment's operator
  token, a made token (`rlt_…`, whoever made it: those go to CI and services, and a deploy would
  otherwise run on its maker's overrides), a machine client, an app their company's identity
  provider signed in for them (enterprise-managed: nobody asked them, so it reads the shared
  values), a workload identity's login, a sync, a deploy or anything roll resolves. Only a person owns one: a set with `type: "personal"` from anything else
  is a 400 that says to sign in (`roll login`, or the dashboard), and so is reading a personal
  history; `GET /v1/secrets/whoami` answers `personal: true` for a caller who can, which is what
  the dashboard offers its personal toggle by. Its owner's folder list shows both rows: the
  shared one (`overridden: true`, its comment, tags and version, still editable) and their
  override right after it, as Infisical shows an override under the secret it replaces. A connection is looked up on every request, so a
  revoked one reads and writes nothing, and what it set stays its person's. Nobody else sees a
  personal value's changes either ("Changes and versions"). Personal values written before this as the operator account (`owner` `operator`: every
  admin's session and the operator's token shared them) can't be told apart by person, so nobody
  reads them any more and no rollback or old change request writes one again; health lists each
  (`operator_made`), whoever it was sets it again from their own session, and the operator's
  token deletes the old row (`DELETE …/secrets/{key}?type=personal`, the one thing it may still
  do to one).
- **Link** (optional): the value comes from a roll resource. See Links.

### Changes and versions

Every write is a **change**: an atomic batch of operations on one environment, with a message, an
author and a time. Every change gets the next number in its project (`seq`). Each operation makes a
new version of its secret, and a delete makes a tombstone version, so history is complete.

- **Check-and-set**, as Vault KV's `cas`: a set or delete may carry `if_version` (`PUT
  …/secrets/{key} {…, if_version}`, `DELETE …/secrets/{key}?if_version=`, each op of a batch), the
  version the writer read; `0` means the key must not exist yet. It's checked in the same
  transaction as the change: if the key moved, the whole change is refused (409 `stale`, naming
  the key and its version now) and nothing is written. The dashboard's editor sends the version it
  showed, and so does setting a key across environments from the grid (each environment's own
  entry, or 0 where it had none), so two people editing one key can't overwrite each other unseen
  (the second sees the error and the new version). On a protected environment a stale read is
  told so before anything else, and a change request keeps the check: `if_version` is checked as
  the request is opened, in the write that records what it's based on, and applying it later needs
  the environment unchanged since. `if_seq` on a batch is the same for the whole environment
  (`roll secrets edit` uses it).
- **History** of an environment is its changes, newest first. A change's detail lists each key with
  what happened (`added`, `changed`, `deleted`, `comment`, `tags`, `link`), its old and new
  fingerprints, and never a value. Values of old versions can be revealed one at a time.
  The fingerprints (`from_fp`, `to_fp`, a version's and a snapshot's `fp`) are there only for a
  caller who may reveal the key, decided key by key; anyone else gets the names and what happened.
  A personal value's change is its owner's alone, as the value is: for everyone else the detail
  leaves that key out (its name and fingerprints too) and `keys` doesn't count it, and a change
  that touched nothing else isn't in their list and is a 404. It is no event either (no
  `secret.changed` or `secret.deleted`, so no webhook or channel hears of it; a change that also
  wrote shared keys names only those). The audit log has the write in a row of its own, which
  only its person reads ("Audit log").
- **Point-in-time rollback.** `POST …/rollback {"to": seq}` or `{"at": ms}` computes the
  environment's state at that point from its versions and writes one new change that brings the
  environment back to it: it sets keys that changed, restores keys that were deleted and deletes
  keys that didn't exist yet. Rollback never rewrites history: the rollback itself can be rolled
  back. It is of the shared keys and the caller's own personal values: another person's
  overrides are left as they are (neither taken back nor restored, and never in its answer),
  and each person rolls their own back with their own rollback.
- **Snapshot.** `GET …/changes/{seq}` with `?state=1` lists every key as it was after that change
  (metadata and fingerprints).
- **Values as they were.** `GET …/values?seq=` (or `?at=` a time) answers a folder's own values as
  they were stored after that change, without rolling anything back: "what did production have
  before the incident". They're as written then: a reference isn't resolved against the past, and
  a live or dynamic link, which stores nothing, and a purged value come back as problems. It needs
  `reveal`, is audited as an export ("as of change #N"), and takes `format=` like any export.
  `roll secrets export --change N` (or `--at 2h`), and the history's "Values then" in the
  dashboard.

### Purge and retention

After a leak and a rotation, the old value shouldn't stay readable in history.
`POST …/secrets/{key}/purge?path= {before_version?}` (`admin`) drops the stored ciphertext of the
key's older versions (default: all but the current one) from the database. The history rows stay,
marked `purged`, so history still says what changed and when. Revealing a purged version answers
404. A rollback that would need a purged value leaves that key as it is and says so in its
`warnings`. A project can also keep old values for a while only
(`PATCH /v1/secrets/projects/{project} {history_days}`, 1–3650, `null` for good): the sweeper purges
versions older than that, never a secret's current version. `roll secrets purge` and a retention
shorter than the project's say what they destroy and ask for the environment's or the project's
name before they go ahead; where there's no terminal to ask on, they refuse unless `--yes`.
- **Change requests.** A request carries its proposed values only while it can still be applied
  (open, approved) or reopened (rejected): applying, closing it or its going stale drops them in
  the same write, so what it wrote lives only in the key's history, where purge reaches it, and
  `…/requests/{id}/values` answers 409 for it. A rejected request that proposed a value for the
  purged key is closed and its values dropped by the purge, and retention does the same to
  rejected requests older than `history_days`.
- **Database copies.** A purge isn't crypto-shredding: a copy of the database from before the purge
  (a backup, a snapshot, point-in-time recovery) still holds the ciphertext and the data key that
  sealed it, sealed by the deployment key, so whoever has both that copy and that deployment key
  reads the purged value. Rotating the project's data key ("Rotating a project's data key") doesn't
  change that: the copy holds the older data key too, and destroying it in the live database
  doesn't reach the copy. A purge is final against a copy once whatever opens the copy's data key
  is gone:
  - **the deployment key**: rotate it ("Key rotation") and destroy the old one once roll secrets
    reports `"resealed": all`, after every product it seals for no longer needs it; or
  - **the customer's key**, for a project with one: move the project to a new KMS key (`PUT …/kms`)
    and schedule the old key's deletion in KMS, which copies from before the move are wrapped by.

  Until then the value stays readable in such a copy until the copy expires.

### References

A value can include other values:

| Syntax | Means |
| --- | --- |
| `${KEY}` | `KEY` in the same environment and folder |
| `${env.KEY}` | `KEY` at the root of environment `env` |
| `${env.folder.sub.KEY}` | `KEY` in folder `/folder/sub` of environment `env` |
| `$${` | a literal `${` |

- References are resolved on the server when values are read with `resolve` (the default for
  `values`, `export` and `roll run`). A reference to another environment needs `reveal` access to
  that environment too.
- Writing one needs it too: a value that references another folder (`${production.KEY}` written
  into staging) is a 403 unless the writer may reveal that folder, as for an import or a base.
  Every reader of the folder reads through it, runtimes included, and a service's runtime read
  follows it whoever reads staging.
- A value references at most 64 folders by environment (`${env.KEY}`, `${env.folder.KEY}`);
  more is a 400, as each is a folder read on every resolve.
- Resolution follows references up to 8 deep, and a cycle is reported with its path:
  `cycle: DB_URL → DATABASE_URL → DB_URL`. A missing key or an unreadable environment leaves the
  reference unresolved. Reads report it in `problems`, and `roll run` fails on it unless
  `--allow-unresolved` is passed.
- A write that adds a reference to a key that doesn't exist, or that makes a cycle, succeeds and
  returns the problem in `warnings`. The dashboard shows it before saving.

### Imports

A folder can import other folders (`[{environment, path}]`, in order): their secrets show up in the
folder as if they were its own, read-only. For each key, the folder's own secret wins, then the
imports in the order listed, and then the base environment (for an ephemeral environment). Imports
are followed up to 8 deep, and cycles are ignored and reported. Imported keys are marked with where
they come from.

#### Sharing across projects

An organisation-wide value (an error tracker's DSN, a shared API key) lives in one project and is
shared with the others, with both sides' consent:

1. The owning project's admin **exports** a folder to a project: `PUT …/environments/{env}/exports?path=`
   `[{project}]` (admin on that folder; audited `exports.set`). `roll secrets exports add <project>`.
   Sharing with a project it isn't shared with yet decides who reads the folder, so it's an admin's
   on their standing role (D16: 403 for a time-boxed elevation; an admin's token acts on its
   person's standing role). From a protected environment, or a folder under a change policy, it's
   also their own signed-in call, as that folder's imports are (403 `needs_session` for any token,
   an admin's or `roll login`'s, and for a call through roll's MCP server; the operator's token
   is unchanged). The route's catalogue row stays `admin`: it can't tell a protected folder from
   any other, and unsharing (a shorter list) is any admin's, a token's too, so an incident can end
   a share at once. Each export is bound to who made it (`created_by`: the person, or a person's
   token until it ends) and counts on every read only while they're still an admin of
   the folder on their standing role: removed, demoted, or only elevated there, it stops (and an
   elevation later never brings it back). Exports that stay keep their maker when the list
   changes.
2. That project's admin **imports** it like any folder, naming the project:
   `{"project": "<id>", "environment": "production", "path": "/shared"}` (admin on the importing
   folder, since every reader of it will read the shared values; refused with 403 unless the folder
   is shared with this project). `GET …/shared` lists what other projects share with this one,
   ready to import. `roll secrets imports add production:/shared --from-project <id>`.

Readers of the importing folder then see the shared values as part of their project, a token
scoped to it too: the export stands in for access to the other project, the one exception to
"nothing reaches an environment its caller can't read", made explicit by the other project's admin.
Values stay encrypted with their own project's data key and are opened with it. The export is
checked on every read, so removing it cuts every import of it off at once. Changes to a shared
value move the importing folder's digest (`roll run --watch` and syncs follow it).

What crosses is stored values only: plain values and managed credentials, never personal values,
the other folder's own imports, a value with a reference, or a live or dynamic link (those would
resolve against the other project's environments and resources).

In the dashboard the imports panel has "From another project" and, under it, "Shared with other
projects" for the folder's own exports; an imported key names the project it comes from.

A protected environment's shared folder never reaches an untrusted consumer (a check, sandbox or
preview), as its own never does. Promotion copies only the folder's own keys (a shared one is the
target's to import, or not). A shared value's fingerprint is its own project's, so compare and the
grid show it apart from a copy of the same value here, and its cell has no fingerprint here.

### Required keys

A project can list keys every standard environment must define, each in a folder
(`PUT …/required [{key, path?, comment?}]`). The overview grid shows a required key as a row even
before any environment sets it (`required: true`). Reading an environment's values reports each
required key it lacks as a problem (`required, but staging doesn't set it`), so `roll run`, checks
and resolves refuse to start without it, as they do for an unresolved reference. An ephemeral
environment counts what its base defines.

**Typed keys.** A required key can also say what its value must be: a `type` (`url`, `int`,
`port`, `bool`, `json`, `email`, `totp`: see TOTP keys) and a `pattern` (a regular expression the whole value matches;
at most 500 characters, checked when it's set). A write, an import, a promotion, a change request
or a new ephemeral environment's overrides with a value that doesn't fit is refused with 400
naming the key and the rule (`PORT must be a port (1–65535)`), never the value. A value with a
reference is checked once resolved: reading the environment's values reports `PORT must be a port`
as a problem, so `roll run` won't start with it. A rollback restores what was there, typed or not.
Edit them in Environments → Required keys, or `roll secrets required add PORT --type port`.
A type added after values exist doesn't change them: the overview grid marks each stored value
that doesn't fit (`misfit` on its cell, the rule it breaks), for a caller who may reveal it.
The dashboard's add and edit forms check a typed key's value as it's typed, with the same rules
and messages (`apps/dashboard/src/lib/secrets-required.ts`).

**Password policies** (Vault's password policies, AWS Secrets Manager's generator rules). A
required key can say what its values are made of: `password: {length, classes?, symbols?}`, a
length of 8–256 every value has at least, and the classes (`lower`, `upper`, `digit`, `symbol`;
default the first three) a value must use one of each of and nothing outside them. `symbols` says
which characters `symbol` means (1–32 ASCII punctuation; default `!#%&*+-=?^_~`), for a target's own
rules: no `@` or `:` in a connection URL's password, no quotes for a shell. Writes are checked as
typed keys are (`DB_PASSWORD needs at least a digit`, never the value). The generators follow it:
`roll secrets set KEY --generate` makes `length` characters of its classes, one of each (a longer
`--generate N` if asked), and so do the dashboard's Generate and Health's New value buttons. Set one in
Environments → Required keys (a length and a set of classes) or with `roll secrets
required add DB_PASSWORD --password-length 32 --classes lower,upper,digit,symbol --symbols '-_'`.

### TOTP keys

A key whose value is a TOTP seed (RFC 6238) hands out the current one-time code, as Vault's TOTP
engine and 1Password's one-time passwords do: CI that logs into a 2FA-protected registry or vendor
console reads the code, never a person's phone. A key is one when it's typed `totp` (a required
key, `roll secrets required add REGISTRY_TOTP --type totp`) or its value is an `otpauth://totp/`
URI.

- **The value** is an `otpauth://totp/…?secret=…` URI (`algorithm` SHA1, SHA256 or SHA512;
  `digits` 6–8; `period` 15–120 s; other parameters, such as `issuer`, are kept and ignored) or a
  bare base32 seed (any case, spaces allowed), which means SHA1, 6 digits and 30 s. The secret is
  80–1024 bits. A typed key's write with a seed that doesn't parse is refused with 400 naming the
  rule (`REGISTRY_TOTP must be a TOTP seed (…): digits must be 6–8`), never the value. Otherwise
  it's a secret like any other: versions, audit, sensitive, references, protected environments.
- **`GET …/secrets/{key}/totp`** answers `{code, expires_at, period}` (`expires_at` in ms: the end
  of the code's step). It needs `reveal`, as a reveal does (the code is a credential), reads the
  seed through the same path (a sensitive key's code reaches only roll's runtimes, an untrusted
  caller gets one only where it could reveal the seed, a reference resolves), and is audited as
  `secrets.totp` with the key's name, never the code: a read of the key, as a reveal is (insights,
  health's `unread`, reach, an alert for a new address). A key that isn't a TOTP key is a 400.
- **Reads with codes.** `…/values?codes=1` and a resolve with `"codes": true` add `<KEY>_CODE`
  beside each TOTP key that parses (its seed stays under `<KEY>`; a name the folder already uses is
  left alone; a sensitive key's code is sensitive too). `roll run --totp-codes` asks for them. A
  code is valid until its step ends, at most `period` seconds: it suits a command that logs in
  right away, not a long-running one (`--watch` doesn't restart for a new code). Such a read is
  never a 304. `roll secrets totp KEY [-e ENV] [--path P] [--wait]` prints the code and the seconds
  left; `--wait` waits for the next code when fewer than 5 s are left.
- **`POST …/secrets/{key}/totp/verify {code}`** checks a code a person typed against the seed, as
  Vault's `POST /totp/code/:name` does, so a service checks second factors without holding the seed:
  it answers `{valid}`, never the seed or the code it expected. The code is 6–8 digits (anything
  else is a 400); the step before and after the current one count too, for a clock a period off.
  - It needs `write` on the key, not `reveal`: it hands out nothing, but every call is a guess at a
    million codes, so only whoever could set the seed may ask, and a service that checks codes
    never gets to read one. `read` alone is a 403. It's asked where the seed is set too: a base's
    or an import's of the same project is only seen with `write` there, and one another project
    shares into the folder is a 403 naming it unless the caller may write it in that project, so a
    writer here never guesses at, or locks, a seed the services of another project check codes
    against.
  - Each code is accepted once: a code (or an older one) after one was accepted answers `false`.
    A new seed (a different value) starts afresh: the old seed's last code and lock don't count
    against it. A new comment, tag or expiry is the same seed, so it keeps both; a check that
    finds the seed set again while it ran answers 409 `stale`.
  - Five wrong codes in 15 minutes lock the seed until that window ends (429 `rate_limited`, a right
    code too), counted per seed in the database every node shares (`totp_checks`), so asking another
    node gives no more guesses. A lock is checked before the seed is opened.
  - Audited as `secrets.totp_verify`: the key and `valid`, `wrong` or `already used`, never the
    code (a 429 isn't). An untrusted caller (`Secrets::untrusted`, an untrusted ephemeral
    environment) never checks against a protected environment's seed; a sensitive key's seed is
    checked too, since nothing leaves.
  - `roll secrets totp verify KEY` reads the code from stdin and exits 1 unless it's valid.
- The dashboard shows a TOTP key's code on its row (**Code**) with a ring counting down its step,
  hidden again as a revealed value is (typed keys only: the row doesn't know an untyped key's
  value). The clients ask for a code (`totp(env, key)` in TypeScript, `TOTP` in Go, `totp` in
  Python) or compute one from a seed they already resolved, a sealed resolve's say (`totpAt`,
  `TOTPAt`, `totp_at`), each checked against RFC 6238's vectors. They take every seed rolld takes:
  base32 of any length, the bits left over dropped.

### Owners

A required key can name its `owner` (a plain name: letters, digits, spaces and `@._-/`, since it goes
into chat notices; `roll secrets required add STRIPE_KEY --owner @payments`, the
Environments view's Owner field): the person or team who supplies it. Health's findings about that
key carry it (`owner`, "ask @payments" in the view), and so does the daily notice, so whoever sees
an expired or missing key knows who decides its new value. The key's rule in its own folder
counts first, else its rule anywhere.

### Insights

`GET …/environments/{env}/insights?path=` shows, for each key of a folder, when it last changed
and by whom, when its value was last read and by whom, how often in the last 30 days, and whether
it's **stale**: unchanged for longer than the environment's `max_age_days`
(`PATCH …/environments/{env} {max_age_days}`, 1–3650, `null` for never). Reads come from the audit
log (reveal, export, resolve and sync pushes) over the last 90 days, and from the key's row: every
read that gives out a value (a reveal, export or resolve, a one-time code, a sync's push, a
placeholder's swap, a revalidation) notes `last_read_at` and `last_read_by` on the rows it read,
wherever it read them through: an import, a folder another project shares (its reader shows as
`project:<id>`; who there isn't this project's to know), an ephemeral environment's base, a
reference. At most once a minute a row, looked up in a read first, so a hot key costs no write. The
newer of the two is the last read; nothing is decrypted. A stale
key is only flagged: it doesn't stop `roll run`, a deploy or a check.

**Daily notices.** An environment with a notify URL (its protection policy's `notify_url`) gets one
notice a day with its health findings (see Health): expired, missing, exposed, expiring and stale
keys, worst first, each with its detail (`findings`), up to 10 per kind in the text, and a link to
the Health view. Weak values aren't in it (that says something about a value, and a channel's
readers needn't be ones who may reveal it), nor unread ones; `decoy_used` is only for a URL a
session or the operator set, and a decoy is stale as any key is (see Decoys). Stale needs a `max_age_days`; live
and dynamic links never count as stale (they change on their own), managed ones do. The same
outbox and retries as approval notices carry it; two nodes never both send it, since the day is
claimed in the same write that queues the notice, and an environment with nothing to say is
looked at once a day too.

**Expiry dates.** Some values stop working on a date roll can't see: a vendor's API key, a TLS
certificate, a trial token. A secret's optional `expires_at` (ms; set in any write's `set`
operation, `null` clears it, leaving it out keeps it) records that date. It's versioned like the
comment, so history, rollback, promote, change requests and backups carry it, and a new value
keeps the date until someone changes it, except a certificate: a new value holding PEM
certificates is dated by the earliest `notAfter` among them, unless the write gives a date, and a
managed key a vendor ends by itself is dated by the vendor's end for each credential roll issues (a
GitLab token's `expires_at`, a Databricks token's lifetime, an Entra password's `endDateTime`; see
"SaaS rotators"). Insights add `expires_at` and `expiring` (within 14 days,
or past); the grid and the environment's list show a clock, with the days left inside two weeks
and "expired" in red after. The daily notice above lists expiring and expired keys too (names and
dates only), for any environment with a notify URL, limit or not. Like
staleness, it's only flagged: nothing stops working in roll. `roll secrets set KEY=v --expires
2027-03-31`, `roll secrets expire KEY --on 90d` (or `never`) and the editor's date field set it.

**Protected values set elsewhere** (1Password Watchtower's reuse check). In a protected
environment, each key's `exposed_in` names the unprotected environments that hold the very same
value: production's database password pasted into staging, where more people, previews and less
vetted code can read it. Values are compared by fingerprint (per project; nothing is decrypted),
stored values only: links and references are expected to match, the empty value is skipped, and so
is a plain key ("Plain keys"). Only environments the caller may read are named. The environment's
list marks the key "also in staging", and `roll secrets insights` prints `ALSO IN staging`. A key
whose value was found leaked carries `leak` ("Leak alerts") until the value changes or someone
dismisses it, and its row says "leaked".

**Read alerts** (Doppler's and 1Password's activity alerts). The environment's notify URL also
hears of reads that look unlike the reader, from the audit log, within a sweep of happening:
- a token or workload identity reading from an address it hasn't read from before (its first
  address isn't news: that's where it runs);
- one principal revealing 30 or more of the environment's values within an hour (someone copying
  it out by hand).

An alert names the principal, the address or the count, the environment and a link to its
activity: never a value. Each is also an audit row (`secrets.alert`, by `roll:alerts`), told or
not: the environment's Activity has an Alerts filter, and audit sinks carry them to a SIEM. The sweep walks the audit log after a cursor; advancing the cursor,
recording the addresses seen and queueing the notices are one write, so two nodes never both
alert, and history from before the first sweep isn't alerted on.

**Weak values** (1Password Watchtower). A key whose name says it's a credential (`PASSWORD`,
`SECRET`, `TOKEN`, `API_KEY`, `PRIVATE_KEY`…, but not `…_URL`, `…_HOST`, `…_ID` and the like) is
judged when it's written, from the plaintext then: a common password, its own key's name, under
12 characters, too few different characters, or under 64 bits of randomness (as if each character
were drawn from its classes). Only the reason is kept (`weak`, never anything of the value), on
`Secret` and in insights, and only a caller who may reveal the value sees it: that it's weak says
something about it. Values with references aren't judged; a value written before this is judged at
its next write. The environment's list marks it "weak", and `roll secrets insights` prints `WEAK`. A change request's values (`…/requests/{id}/values`, for
reviewers who may reveal them) carry `proposed_weak` too, so a guessable credential is caught before
it's approved. The add and edit forms' "Generate" fills in 48 random
letters and digits made in the browser (rejection-sampled, like the CLI's `--generate`), so the fix
is one click.

### Health

`GET …/health` (`roll secrets health`, the dashboard's Health view) is every finding above in
every standard environment and folder at once, worst first, so none waits on someone opening the
right folder: `leaked` (a value found leaked and still the key's, see "Leak alerts"), `decoy_used` (a decoy key's credential was used; only the project's admins see it, signed in or
the operator, see Decoys), `off_policy` (the project is below roll secrets' policy, "Guardrails": its `production`
(`key` empty), its `leaks.rotate` (`environment` and `key` empty), or a sync of a kind the policy
leaves out or storing a cloud key under `no_stored_cloud_keys` (`key` the sync's id; such a sync
isn't also `stored_cloud_key`), or a `breakglass` list naming someone under `no_breakglass`
(`environment` and `key` empty); the detail says the floor and how far it is), `identity_refused`
(an enabled workload identity that making one refuses now, saved before a rule or before the
shared-issuer rule knew a spelling of its issuer: its logins are refused until an admin makes it
again; `key` its id, `environment` and `path` empty, the detail the rule's reason; see "Workload
identities (OIDC)"), `backup_failing` (the project's scheduled backup failed its last run, so the
newest one in its bucket is older than it should be: its maker may no longer back the project up,
its bucket left the project, or it grew past what a restore takes; `key` the bucket, `environment`
and `path` empty, the detail the run's error; gone at the next good run, see "Backup and
restore"), `sink_failing` (serious, the project's admins only: an audit sink whose deliveries have
failed for over 30 minutes, so the SIEM is missing the project's rows, which wait for it; `key` its
id, `environment` and `path` empty, the detail its host and last error; gone at the next delivery
that works, or once it's paused or deleted; see "Audit log"), `production_unprotected` (the project's `production` has no protection
policy, as projects made before new ones started with it protected: checks, sandboxes and
untrusted previews may read it and nothing there needs approval; the detail names what reaches it,
owners, admins and developers who name it by handle, and the checks and sandboxes that resolved it
in the last 90 days from the audit log; `key` is empty; nothing changes it but an admin, the
dashboard's "Protect production" setting `{"protected": true, "approvals": 0}`), `expired` (a
key past its `expires_at`, or a SaaS rotator whose registered credential has ended:
`environment` empty, `key` its name), `rotation_failing` (a managed key's scheduled rotation fails: the
database, vendor, product or rotator refused or didn't answer; the detail says why, the old
credential keeps working, and the sweeper tries again; cleared by the next rotation that works, or
when the key's value or link changes: set by hand or unlinked, nothing is failing any more; an
encryption key's scheduled rotation too, `key` its name and `environment` empty, tried again after
a backoff),
`link_lapsed` (serious: a link to another product's resource, a database, bucket, stream, queue or
search cluster, whose writer may no longer do on that resource what the link hands out, "Who links
a resource": it reads and issues nothing, and its managed credential isn't rotated, until someone
who may links it again; the detail names the writer),
`revoke_failing` (a credential roll retired, or a lease that ended, that it couldn't revoke yet: it
still works until roll can; cleared once it does; also a public certificate whose revocation the CA
hasn't taken yet, `environment` empty, `key` the registration's name; `GET …/rotations`, `roll secrets rotations` and
the Health view's "Managed credentials" list every managed credential with its schedule and last
failure; `roll secrets rotations --rotate-due 7` rotates every one due within a week, or failing,
in one run, for an operator's maintenance window, and fails if one does), `missing` (a required key an environment doesn't define, through its
imports and base), `exposed` (a protected value also in an unprotected environment, or a public
certificate linked into a protected environment whose private key is also linked into one that
isn't: "public certificate web's private key is also linked into development"), `public`,
`weak`, `backup_left` (someone who may no longer back the project up took a backup in its history,
`history_days` or else 90 days, that carried registrations' keys: `key` the person, the detail what
it carried and what to do, re-issue a CA, rotate a credential; only for its admins; offboarding
writes a `backup.left` audit row saying the same, and that a schedule they set up stops; an admin
account's backup from their session is theirs too (its audit row's actor is the person; a row
from before that keeps them beside it, `taken_by`), and offboarding visits each project they
backed up, member or not; one taken from an admin's session before either was kept is the
operator's, which nothing flags),
`unplaced` (a key bound to hosts without a `header` or `query`, from before a placement
was required: a trusted reader's placeholder may ride in any header, and an untrusted consumer's
doesn't swap; see "Using a key without seeing it"), `public_repo_no_leak_rotation` (a warning: a
repository the project stands for, `counts_for_repo`, that anyone may read, while its
`leaks.rotate` is `off`, so a value pushed there is world-readable at once and roll only reports
it; `key` is the repository, `environment` empty, and the detail says where it's public, roll code
or the GitHub repository it mirrors, and what to do, `roll secrets leaks managed` or the dashboard's
"Leaked keys"; roll code says where from what it already keeps, a repository's visibility and its
GitHub link's `private` as connecting, each delivery and GitHub's `public` and `repository`
(`publicized`, `privatized`) events last said, never by asking GitHub, on every node of a cluster
(the control database is shared; one that doesn't answer is logged, not taken for private); for
whoever reads the whole project; under a policy that keeps `leaks.rotate` managed it's the
`off_policy` finding instead, never both), `expiring` (within two weeks: a key's
`expires_at`, so a vendor's key roll hasn't rotated in time, or a SaaS rotator's
`credential_expires_at`, listed by its name with `environment` empty, never with the credential),
`certificate_expiring` (a certificate a project CA signed for a CSR that ends
within two weeks: links' certificates are replaced by roll, a CSR's only by whoever asked; `key` is
its names, `path` its CA), `kubernetes_unscoped` (a Kubernetes cluster registered before namespace
allowlists, `key` its name: a link to it may name any namespace and make cluster-wide roles until a
project admin sets its namespaces; ["Kubernetes service-account tokens"](#kubernetes-service-account-tokens)), `sync_stopped` (serious: a sync whose maker may no longer push
it, gone or no longer allowed to make it, `key` its id: its target keeps what it had until someone
who may makes it again), `sync_holds_sensitive` (serious: a key tagged `sensitive` after a sync
pushed it, `key` the sync's id, `detail` the key and its name at the target: the sync never pushes
or deletes it now, so the platform keeps its last value in plain text until someone deletes it
there; rotate it if its value matters), `operator_made` (a sync, a workload identity, a folder shared with
another project (`key` the project), an open secret request or share link, a gateway, a live ACME
binding, a live placeholder, an audit sink (the admins' only, `environment` empty, `path` `/`,
the detail its host, never its URL), a registration links act through (a CA, an SSH CA, a SaaS
rotator, a public certificate, a rotator, a database outside roll, a GitHub App, an AWS role or
IAM user, a cloud account, a Kubernetes cluster, a Snowflake account, an Atlas project, a
directory), a backup schedule (those the admins' only, `environment` empty, `path` `/`), an
environment's approval notices' URL (the admins' only, `key` the environment, also when it was set
before roll recorded who) or a key's host binding (`key` the key's id), made as the operator
account: "made by the
operator account: re-save to bind it to a person"; or a personal value the operator account was
given, which nobody reads any more ("Secrets", `key` its key). Before makers
were people, an admin's session made them as `operator`, which would act forever after the admin
was demoted or disabled; nothing is migrated, since nothing tells those from what the deployment's
own token made. Making the sync again, or the identity (or setting its pinned keys again), sharing
the folder again, asking or sharing again, adding the gateway again, or making a new ACME binding
(and revoking the old), from a person's session binds it to them; an old placeholder ends by itself
(revoke it to end it sooner). Dynamic leases aren't flagged: the deployment's own token takes them
as `operator` too, and one an admin's session took before leases were the person's ends at its
expiry (revoke it to end it sooner). `key` is its id, an identity's, share's, gateway's or
binding's environment and folder empty; `adopt` names its kind where a standing admin may adopt it
instead: see "Adopting what the operator account made"),
`syncs_faked` (serious: the server sends every sync to a local fake, `ROLL_SECRETS_SYNC_FAKE`,
so nothing reaches the real platforms; `environment`, `path` and `key` empty, the detail names the
fake; see "A local fake for every platform"),
`stored_cloud_key` (a recommendation: a sync that signs in to AWS, Google or Azure with a key
stored in roll where it could sign in without one; `key` is the sync's id, the detail says what to
use instead; see "Syncing without a cloud key"),
`identity_by_name` (a warning: an enabled GitHub Actions identity whose subject and claims pin
neither `repository_owner_id` nor `repository_id` to a number, so it trusts a repository by name
only, and a name is registered again by someone else once its owner is renamed or deleted; logins
still work; `key` is its id, `environment` and `path` empty, the detail the claim to add; see
"Workload identities (OIDC)"),
`identity_any_ref` (a warning: an enabled GitHub Actions or GitLab CI identity whose subject names
one repository but has a wildcard after it, `repo:acme/web:*` or `…:ref:refs/heads/*`, and no
claim rule pins `ref`, `job_workflow_ref`, `workflow_ref` or `environment` (GitLab: `ref`,
`ref_protected` or `environment`) without one, so a job on any branch anyone who may push there
makes logs in; one wider than a repository is `identity_refused` and doesn't log in; logins still
work; `key` is its id, `environment` and `path` empty, the detail the claims to pin),
`ca_public_domain` (a warning: a private TLS CA made before CAs refused a top-level or public
domain, whose domains name one, `com`, `github.io` or a single label such as `internal`; it keeps
signing; `key` is its name, `environment` and `path` empty, the detail the domains; make a CA for a
domain of your own and move to it),
`ca_key_unopened` (a warning: a CA whose older key, kept by a renewal while its certificate lasts,
doesn't open, from a damaged row or a data-key rotation that missed it; the CA still signs with its current
key, and that key's leaves get a 503 for their CRL; `key` is its name, `environment` and `path` empty,
the detail which key; renew the CA with a new key and reissue what the older one signed),
`stale`, then `unread` (nobody revealed, exported, resolved or synced it in 90 days,
and it's older than that: its row's `last_read_at`, as Insights read it, so a read through an
import, a shared folder or an ephemeral environment's base counts for the key read; keys read in
their own folder in the 90 days before the column started with that read). Each `Finding` names the environment, folder and key where it's set,
with a detail (the other environments, the reason, the date): never a value, and nothing is
decrypted. Only what the caller may read is listed, and `weak` only where it may reveal.
A plain key ("Plain keys") is never `exposed`, `weak` or `public`.

**Levels.** Each finding carries its issue's `level`: `critical` (`leaked`, `decoy_used`),
`serious` (`expired`, `missing`, `exposed`, `public`) or `warning` (everything else). Open
`critical` and `serious` findings are the ones to fix now: the Health tab's count, the
canvas card's "N to fix", Home's "Secrets to fix" and `roll secrets health`'s exit code count those, and nothing a
person dismissed.

**Leak alerts.** A leak ("When a value leaks") is a lasting alert, as GitHub's secret scanning
alerts ([docs](https://docs.github.com/en/rest/secret-scanning/secret-scanning)) and Infisical's
secret scanning findings ([docs](https://infisical.com/docs/documentation/platform/secret-scanning/findings))
are, not only a row in the feed: each shared value a leak matched is recorded in `leak_alerts` in
the same write as its `secret.leaked` row, with where it was found (a roll code repository, text
someone reported published, a push let through with break glass), when, and whether roll can rotate
it. It's the `leaked` finding on Health, with `leak: {found, first_at, last_at, rotatable}` and a
detail saying what to do: rotate it (`…/secrets/{key}/rotate`, the Health view's Rotate) when roll
can, else revoke it where it was issued and set a new value. The key's row carries it too
(`leak` on its insight, "leaked" in the dashboard), and so do the daily reminder and `roll secrets
health`. It resolves on its own once the key holds another value: a rotation, a new value, or the
key deleted. Nothing else closes it, and the same value found again only moves `last_at`. A
personal value's leak has no alert (only its owner sees the value); its `secret.leaked` row stays.

**Adopting what the operator account made.** An `operator_made` finding with `adopt` (an audit
sink, an approval notices' URL, a host binding, a gateway, an ACME binding, a workload identity, a
backup schedule, a placeholder, or a registration links act through) can be adopted rather than
made again: `POST …/adopt {kind, id}` (the finding's `adopt` and `key`; the Health view's Adopt)
makes the caller its maker, so from then on it acts only while they may, as everything a person
made does. It's a standing admin's of the project who is a person, signed in or with their own
token (400 for the operator account, 403 for an elevated admin: an elevation ends, and what it
adopted would act past it), one write that changes it only while its maker is still `operator`
(404 otherwise: never another person's), audited as `registration.adopt`. To remove one instead,
delete or revoke it where it's registered; the finding's detail says how. Syncs, folder shares,
secret requests and share links aren't adopted: each pins what its maker may do when it's made, so
it's made again.

**Dismissing a finding.** A finding that isn't to fix can be dismissed with a reason, as GitHub's
secret scanning alerts are: `revoked` (the leaked credential was revoked where it was issued),
`false_positive`, `used_in_tests` or `wont_fix`, and a one-line comment (`POST …/health/dismiss`,
the Health view's Dismiss, `roll secrets dismiss ISSUE KEY --reason …`). It stays on Health, dimmed,
with `dismissed: {reason, comment?, by, at}`, and stops counting: not in the badges, Home, the
daily reminder or `roll secrets health`'s exit code. `POST …/health/reopen` (`--reopen`) takes it
back. Both are audited (`health.dismiss`, `health.reopen`). A caller dismisses only a finding it
sees now, with `write` where it is (`admin` of the project for one with no environment). A
`leaked` finding's dismissal holds for the value that leaked: another value found leaked opens
again.

**In CI.** `roll secrets health` exits non-zero only on open findings at `--fail-on`'s level or
worse: `critical`, `serious` (the default), `warning` (any finding) or `never`. Dismissed findings
never fail it, so it can gate a pipeline. With `--json` it prints the answer and fails only when
`--fail-on` is given.

**In the browser.** `public` is a server's credential under a name a framework puts in the
JavaScript it sends to every visitor: `NEXT_PUBLIC_` (Next.js), `NUXT_PUBLIC_`, `EXPO_PUBLIC_`,
`REACT_APP_`, `VUE_APP_`, `GATSBY_`, `STORYBOOK_`, `VITE_` and `PUBLIC_` (SvelteKit, Astro). It's
a credential when its value has a server-only shape (`sk_live_`, `whsec_`, `ghp_`, `xoxb-`,
`SG.`, a private key, a connection string with a password…), when it links a field its provider
marks secret (a database's password or connection string), or when its name says so (`SECRET`,
`PASSWORD`, `PRIVATE_KEY`, `SERVICE_ROLE`), as does a reference to such a key
(`NEXT_PUBLIC_X=${STRIPE_SECRET_KEY}`). Keys made to be public aren't flagged: Stripe's
`pk_live_`, a Firebase or Maps browser key, Supabase's anon key. The write that sets one warns
(`warnings` on the answer), and health lists it with the framework and what it holds
(`NEXT_PUBLIC_ keys go into the browser bundle (Next.js), and this one holds a Stripe secret key`).
What kind of credential it is comes from the value, so a caller who may not reveal it (and the
daily notice's channel) sees "a server credential" instead.
Judged when a value is written, as `weak` is (a value written before this is judged by its name
and link only), so health decrypts nothing.

**Keys no code reads.** With `?code=1` (`roll secrets health --code`, the view's "Check the code"),
health also lists `unreferenced` keys: ones no repository on the project's canvas mentions on its
default branch, looked up in roll code's search index (rolld's `CodeRefs`; roll secrets reads no
files). A mention anywhere counts, as a case-sensitive substring, so a key that might be read is
never flagged. It's a search per key and repository (up to 500 keys), so only on request, and any
repository that can't be searched here (the index not ready, roll code off) makes the check say
nothing at all rather than guess. Whether a name appears in a repository says something about its contents,
so the check is only for a caller who may read every repository on the canvas (`Grants::reads_code`:
with roll-access, the caller's Grant for `code` read on that repository; until then, the operator):
anyone else gets a 403 that doesn't name it (that would tell a caller who can't see the canvas
the repository is there). In the
dashboard each finding fixes where it's listed: a weak key's "New value" (48 random characters
made in the browser) and an expired or expiring key's new date, each one change, or a change
request where the environment is protected. "New values for all N in Staging" does every weak key
of one environment at once: one change (or one change request) with a random value for each. The
Health tab and the project canvas's Secrets card carry
the count of findings to fix now (open `critical` and `serious` ones, "Levels"), and Home lists them
across every project (`GET /v1/secrets/findings`, `roll secrets health --all`). A leak's row has
Rotate where roll can rotate it, and every finding has Dismiss (Reopen once dismissed).

Health, `POST …/leaks`, `POST …/scan`, `GET /v1/secrets/search` and `GET /v1/secrets/findings` filter each
finding by the caller's own access: roll secrets asks the caller's roll-access Grant, so
roll-access lets a token limited to some environments or folders call them (health, leaks and scan are
`filters_itself` in its catalogue, search and findings take any grant) and its answer just leaves
the rest out. Keep the filter in each: without it, the mark would let such a token see the whole
project.

### Compare and promote

- `GET …/compare?from=development&to=staging&path=/` lists every key in either environment with a
  status: `same`, `different`, `only_from` or `only_to`. Fingerprints decide; no value is revealed.
  A key in both that the caller can't compare (it may not reveal one side, or one is sensitive) is
  `hidden`: equality would test guesses against a value it can't read.
- `POST …/environments/{to}/promote?from={from}` copies the selected keys (values, comments, tags and
  links) from one environment to another as one change in the target. On a protected target, it
  opens a change request instead. The target keeps its own `use-…` opt-ins and `sensitive`: a
  promote moves values, not who may use them, so it never opts a key in or out (it leaves the
  source's `use-…` tags behind) and never takes `sensitive` off (`names::carried_tags`). A key
  whose only difference is the source's opt-ins is `same`. Past 16 tags, the source's last tags
  are the ones left behind, never the target's own.
- **Review before it writes.** `{"dry_run": true}` in the same body answers 200 `PromotePlan` and
  writes nothing: each key it would add or change (`what`: `added`, or `changed` for the value,
  `comment`, `tags`, `link`, `expiry`) with fingerprints (the target's now → the one it would get,
  only where the caller may reveal the key there, as a request's diff), and `request: true` when the
  target takes changes only through approvals. A promote never removes a key: one only in the
  target stays. A row's `per_environment` says why the key probably differs between the two by
  design, so clients leave it unticked unless asked: the target's own credential (it's linked
  there), a link to a resource of the source's (live or dynamic; a managed link gets a credential of
  the target's own, so only a changed key counts), or, for a key the target already has, a name that
  says it's an address (`*_URL`, `_URI`, `_DSN`, `_HOST`, `_HOSTNAME`, `_ENDPOINT`, `_DOMAIN`,
  `_ORIGIN`) or a credential (a word `strength.rs` counts: `SECRET`, `PASSWORD`, `TOKEN`, `API_KEY`…).
  A key the target lacks is what promoting is for, so its name never does. Each row's
  `source_stamp` is the key as the plan saw it in both places (a digest of the source's version,
  comment, tags, link and expiry and of the target's own version; never of a value). The apply
  sends the reviewed keys back as `expect: {KEY: stamp}`, and then copies exactly what was
  reviewed over exactly what was shown: a source key written since (by a person, a rotation or a
  sync), gone, or another that now differs, or a target key written since, is 409 `stale` naming
  them, and nothing moves. The target is checked again in the write that applies (or in the one
  that opens the change request).
  Without `expect` the apply copies what the source holds when it runs. Doppler and Infisical
  don't copy across environments blind either: Doppler's change requests show "the sets of secret
  changes presented in a diff format" before anything merges
  (<https://docs.doppler.com/docs/change-requests>), and Infisical's overview compares environments
  side by side before a value moves
  (<https://infisical.com/docs/documentation/platform/secrets-mgmt/project>).
  - **Dashboard:** Compare ticks every key the plan would add or change except those with a
    `per_environment` (shown beside the key), and Review lists the ticked keys as added or changed
    with their fingerprints. A row's values are masked until its reveal, which reads both sides
    through `…/secrets/{key}/value` (audited, so only for whoever may reveal them). Promoting
    takes a confirm naming the target ("Promote 3 keys into Staging", or "Open a change request in
    Production") and sends the ticked rows' stamps. A folder's own Promote opens the same review
    with its selection ticked.
  - **CLI:** `roll secrets promote` with no keys takes the keys without a `per_environment`
    (`--all` takes those too; named keys are taken as named), prints them (`+` added, `~` changed,
    fingerprints, then what it left out and why) and asks on a terminal. With no terminal it
    refuses unless `--yes`. `--dry-run` only prints (`--json`: the plan). The apply sends the
    printed keys' stamps, so a source that moved after the listing is refused, never promoted unseen.

## Links

A **link** makes a secret's value come from a resource in the same project. The resource must be on
the project's canvas (a workspace resource). Each resource kind has a **link provider**: a small
trait in `crates/roll-secrets/src/links.rs`, implemented in `crates/rolld/src/secrets.rs` by calling
the product's own HTTP API in process. `roll-secrets` has no list of kinds: a product makes its
resources linkable by registering a provider. That is how roll search, roll apps and future
products join without changes here.

A live link's value changes however its credential does: roll rotating it, a password reset or
restore through the product, `ALTER ROLE` over SQL. Watches, syncs, roll apps' redeploys and
conditional reads follow the folder's digest, so the digest counts each live value's keyed
fingerprint as the product answers, read at most every 10 seconds (only the fingerprint is kept,
never the value). It moves at once, on every node, when roll rotates the credential and when a
product's own password, reset or restore route succeeds (rolld tells roll secrets:
`Secrets::source_changed`).

```rust
pub trait LinkProvider: Send + Sync {
    fn kind(&self) -> &str;                                   // "postgres", "search", …
    fn fields(&self) -> &[Field];                              // url, host, password, api_key…
    fn read(&self, r#ref: &str, field: &str, opts: &Opts) -> Result<Value>;          // live
    fn issue(&self, r#ref: &str, opts: &Opts) -> Result<Issued>;                    // managed/dynamic
    fn revoke(&self, r#ref: &str, handle: &Handle) -> Result<()>;
    // live: the resource's own credential, asked of the product as `caller`; notes for them, or
    // None. A failure says whether the credential may have changed anyway (SourceFailed::changed).
    fn rotate_source(&self, r#ref: &str, link: &Link, caller: &Caller) -> Result<Option<Vec<String>>, SourceFailed>;
    // another product's resource: the actions linking it asks on the resource ("Who links a resource")
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks>;
}
```

A link is `{kind, ref, field, mode, options}`:

- **`live`** (a connection URL, a host, a bucket's endpoint): the value is read from the product
  when it is resolved, so it is always current. If the product rotates the password, the next read
  has the new one. History records the link, not the value. Rotating a live link (`…/secrets/{key}/rotate`,
  `roll secrets rotate KEY`; an admin's, as it changes every environment that links the resource)
  resets the resource's own credential where it has one: a Redis or NoSQL database's password, a
  Postgres branch's own role (below). The answer's `warnings` say what else the rotation reached
  and who still holds the old one; it's a `secrets.rotate` row like any rotation.
  - **Asked as the caller.** Being an admin of the folder isn't being anyone on the product: the
    product's own route is called in process through rolld's gate as whoever asked (a person as
    their session is now, a token as its rules; the operator and roll's own work, a leak's
    rotation, as the operator), so roll-access decides it as their own request would be (reveal
    on the database; `admin` on the project for a Postgres link's, since roll MCP's #1585), and
    the product's audit names them. Who can't be asked as (a workload identity's login, a sync)
    gets a 403. A leak's automatic rotation goes as the operator.
  - **Recorded when it may have changed.** A product that fails after it swapped the credential
    (a 5xx; roll apps' 409 for a redeploy that failed and kept the new password), or doesn't
    answer in time, still moves every reader on: the folders' digests move, the syncs that push
    it check theirs, and the `secrets.rotate` row says it failed and may have changed
    (`rotation.failed`), before the error is the answer (a 502). The key it was asked for is
    failing on health (`rotation_failing`) until a rotation works, a person's as a leak's: they
    may have stopped waiting for it.
  - **Waited for 5 minutes at most.** rolld waits 5 minutes for a product to give a resource a
    new password (a Redis or NoSQL database's, a Postgres branch's role), and 20 minutes for
    roll apps' rotation (it redeploys first and follows the redeploys for 15). Then it drops the
    call (in process, with the handler and any hop to another node) and the rotation failed and
    may have changed: "… didn't answer within 5 minutes, so the credential may or may not have
    changed". The claim goes as the call ends, so a hung product holds neither the resource nor
    one of the node's four leak rotations for longer. A leak's is failed, as for a product that
    failed after the swap. roll apps' own rotation runs on a task of its own and ends by itself.
  - **One at a time, answered within a minute.** A rotation claims the resource
    (`live_rotations`, with who asked and the key it was asked for) before its product is asked;
    asking again while it runs answers that one with a 202 and
    `pending: {kind, ref, started_at, key}`, and starts none. The request waits 50 s at most (the
    edge cuts one at 100 s): past that it's a 202 with the same `pending`, whatever the link's mode
    (a managed link's issue can be slow too), and the rotation goes on and records itself as it
    ends. `roll secrets rotate` says it's still going. A leak's rotation is never answered by one
    already running (the leaked value may be the password it set): it fails with a 409, and the
    leak's `rotation.failed` says so.
  - **Recorded when its node stopped.** The node running a rotation says so every minute while
    its product works (`live_rotations.seen_at`), for 45 minutes at most, so a slow one (roll
    apps' redeploys, 15 minutes) doesn't lapse. rolld's own wait (above) ends every call well
    before that; the ceiling is for a provider that doesn't. A claim lapses 20 minutes after its
    node went quiet, or after those 45 minutes: it stopped between asking the product and
    recording the answer, or the product never answered, so the credential may have changed. The sweeper for these
    (every 30 seconds, independent of product calls), or the next rotation that takes the claim over,
    records it in the write that lets it go: a `secrets.rotate` row as whoever asked it, "the
    rotation started at … didn't finish (its node stopped midway)", with `rotation.failed`, as for
    a product that failed after the swap, and the key it was asked for is failing on health
    (`rotation_failing`) until a rotation works. Then every reader moves on, and the syncs that
    push it check theirs.
- **`managed`** (an access key pair, a stream API key): roll secrets asks the product to issue a
  credential, stores it as the secret's value (encrypted, versioned), and can **rotate** it, on
  demand or every `rotate_days`. Rotation issues a new credential, makes it the current version, and
  revokes the previous one after `grace_minutes` (default 60), so running services have time to
  pick up the new value. A product that knows every consumer runs on the new one (roll apps, once
  its instances have restarted) ends the previous version sooner, in process
  (`Secrets::retire_previous_now`, no route): as the maker of what asks, with a rotation's `write`,
  it makes that version's retirement due now and revokes it after its transaction. Any key holding
  the credential names it (a pair's either key), the current version is refused (400), asking again
  changes nothing, and the audit row (`secrets.rotate`) names the key only. With `rotate_window` (as AWS Secrets Manager's schedule window: `"sun
  02:00-04:00"`, `"mon,thu 22:00-01:00"`, `"daily 03:00-05:00"`; UTC, at least an hour, ending past
  midnight on the next day), a due rotation waits for the window to open and runs inside it, so a
  credential changes only when you expect it to; `next_due` says when that is. A window goes with
  `rotate_days`, on a managed link.
  Keys of one environment that share a credential (a login's username and password, in any
  folder) rotate together: rotating one rewrites them all, so a
  person or token needs write on each of them, as for any other write of them. Without it the
  rotation is refused before anything is issued (403 saying how many other keys share it, never
  which), and the answer lists only the keys the caller may read. roll's own rotations (scheduled,
  for a leak, a recovered project's) rewrite every key that shares the credential.
  **A deleted key's credential** is retired as a rotated one is, once no key in the environment
  holds it: it keeps working for `grace_minutes`, then the sweeper revokes it. A delete meant to end
  what the key reaches (an unlinked resource; a deleted service, whose folder roll apps' purge
  deletes so) asks for `retire_now` (an op's
  field, `?retire_now=true` on a key's or a folder's `DELETE`, the argument of
  `Secrets::delete_folder_as_maker` and of `Secrets::delete_keys_as_maker`, which takes only the named
  keys out of a folder as their stored maker may now, as roll apps does with a moved service's
  link keys): with the delete's own permission, every credential the key held ends now, the
  current one and a previous version's still in its grace, each once no remaining key holds it
  (a pair's other key, a key of the same folder: a folder's delete takes them all). They're
  revoked after the change commits (a failed revoke is the sweeper's, at once), and a
  `secrets.rotate` audit row names the keys, never a value. A change request carries it for its
  reviewers to see.
- **`dynamic`** (short-lived credentials): each resolve that asks for it (`roll run`, an app's
  start) issues a fresh credential with a TTL (`ttl_minutes`, default 60, at least 15 minutes, at most 7 days), recorded
  as a **lease**. Leases are revoked when they expire, or at once with `DELETE …/leases/{id}`, and
  when the person they were issued to leaves the project or their account is disabled. A person
  who stays but is narrowed (a developer limited to `development`, an admin made viewer, an
  elevation ended) loses at once the leases issued to them, or through a token of theirs, in the
  folders they may no longer reveal, each a `lease.revoke` row naming them (`member_changed`, after
  the role's change, outside any transaction); the ones their role still reveals keep working. The
  same goes when the environment changes under them: protecting it (a developer's role reaches
  only environments that aren't protected) or renaming it (rules name environments by slug)
  revokes, after the change commits, each live lease there whose holder (the person or token it
  was issued to, as they are now) may no longer reveal its key, with a `lease.revoke` row saying
  why ("…, it was protected"). Folder policies decide approvals, not who reads, so they narrow
  nothing. A
  long-running consumer renews instead of restarting: `POST …/leases/{id}/renew` pushes the expiry
  out by the link's TTL (at most 30 days from issue), and the provider follows where the product
  enforces its own expiry (a Postgres role's `VALID UNTIL`). A resource no longer the project's (moved
  to another project, or off the canvas) isn't renewed: 409, and its lease ends when it's due. An
  answer that issues one says when each lease ends (`lease_ends`). `roll run --watch` renews each
  lease at two thirds of the life it has left, a failed renewal tried again well before it ends
  (["Renewing leases"](#renewing-leases)), revokes the ones a restart replaced once the command holding them has stopped,
  and revokes the last ones when the command ends (`--keep-leases` leaves them to their TTL).
  `roll run` without `--watch` execs the command, so nothing renews them: it says so on stderr,
  naming the keys and when each lease ends (the lease list's `expires_at`), and runs anyway, since a
  migration or a one-off job is done long before its TTL. Something long-running wants `--watch`,
  or a link with a longer `ttl`. `Values.dynamic` names the keys that hold one, for a consumer that can't renew
  (a service that scales to zero refuses them). Only
  the lease's metadata is stored, never the credential.
- **When a secret, an environment or the project goes**, what it issued is revoked first, while
  the project's key and registries (rotators…) can still reach it. A revocation that fails (the
  product or the customer's endpoint is down) stays as a lease that's already due, and the sweeper
  retries it; a purged project keeps its key and registries until its last lease is revoked, then
  they go too. Nothing it issued outlives it unrevoked. A key's delete makes a tombstone version.
- **Deleting a standard environment** keeps it for the same recovery window as a project
  (`ROLL_SECRETS_DELETE_WINDOW_DAYS`, 7 days unless set), as Google Secret Manager's delayed
  destruction and Azure Key Vault's soft delete do:
  - first the refusal says what breaks, and anything that does asks for `?confirm=<slug>` (409
    `confirm_required`; also asked of every protected environment). Names only, never a value:
    - `${staging.X}` in another environment of the project, and folders here or in other projects
      that import from it;
    - roll apps services that deploy from it or read it through a `roll://` variable: their next
      deploy, or a wake that resolves at runtime, fails;
    - agents sandboxes copying from it: they lose those values;
    - its syncs, which stop: the copies they pushed stay at their targets until removed there;
    - workload identities and roll-access tokens whose scope names it and that reach it, judged as
      reach judges them (a person's own token only within their own projects, so another person's
      "every project, `staging`" token isn't named here); their names only for a project admin,
      and anyone else sees that one is there;
  - a protected environment whose policy asks for approvals (`approvals` ≥ 1) is deleted through a
    change request with those approvals and every folder policy in it (`"action":
    "delete_environment"`, answered 202 `{request}`; a leaked key's rotation is the other action,
    `"rotate"`, "When a value leaks"), exactly as deleting one of its folders is;
    applying it (`delete` there) is the delete, and an admin's `bypass` is audited as any other.
    With `approvals: 0` (a new project's `production`) the confirmed delete is direct;
  - one write decides: it checks again that the environment may go (no ephemeral environment based
    on it, a change request still approved), marks it deleted, ends its placeholders (and the
    interception CAs that named their hosts), one-time shares, secret requests and decoys, and is
    audited (`environment.delete`: who, and the window's end). Only then is what it issued revoked
    (leases and managed credentials, each kept as a due lease the sweeper retries if its product
    doesn't answer). A delete that write refuses revokes nothing;
  - through the window nobody reads it: every route answers 404 for it, it's left out of listings,
    search, health, insights, syncs and rotations, and a reference to it is a problem that says so
    ("references staging, which was deleted; recover it or change the reference"). Its slug stays
    its own until the purge (a new environment of that name is a 409 that says when);
  - `POST …/environments/{env}/recover` (`admin` there) brings it back: references resolve again,
    dynamic leases are issued afresh on the next read, and managed links get new credentials at once
    (`rotated`, `rotation_failed`; audited as `environment.recover`). `GET /v1/secrets/deleted`
    lists it, with `environment`, for those who may recover it, as does Home's "Recently deleted";
  - after the window, once nothing it issued waits to be revoked, the sweeper purges every row of it
    in one write with its audit row (`environment.purge`); then it's a 404. An environment of a
    deleted project waits for its project.
- **Deleting the workspace project** (`DELETE /v1/workspace/projects/{id}`) can't destroy secrets
  by accident, as AWS Secrets Manager's and Azure Key Vault's waits can't:
  - while the project holds any value, a protected environment (other than `production` with the
    policy every project starts with: no approvals, no approvers), an encryption key, a certificate
    authority, a workload identity, a registered resource (a rotator, an outside database, a
    directory, a Snowflake account, an Atlas project, an AWS user or role, a cloud account, a
    Kubernetes cluster, a GitHub App, a gateway) or an audit sink, roll secrets refuses it
    (`roll_workspace::Workspace::before_delete`): 403 for anyone who may not `admin` the project's
    secrets (asked of the caller's grant, as every secrets route does; the 403 says nothing about
    what it holds), and 409 `project_holds_secrets`, naming what goes, until a secrets admin
    repeats the project's name or id in `?confirm=`. Workspace `delete` alone is never enough. The
    project's overview says what would go and for how long (`deletion`); the dashboard's dialog
    says exactly that and passes the name typed into it;
  - then what it issued is revoked: leases and managed credentials, its decoys, its workload
    identities' tokens (roll-access's grants, so an old one doesn't work after a recovery either),
    its placeholders, and the interception CAs of consumers that held a placeholder of it that name
    its hosts (`recheck_intercept_cas`; they get a new one, without its hosts, from
    `…/intercept-ca`). Its one-time shares and secret
    requests end, its gateways' links close and open nothing more, and its CAs answer ACME with
    `unauthorized` (their CRLs are still served). The rest is kept for a recovery window
    (`ROLL_SECRETS_DELETE_WINDOW_DAYS`, 1–90 days, 7 unless set). The delete is audited in the
    project's log (`project.delete`: who, and the window's end). Through the window nobody reads
    it: every route answers as for an unknown project, resolves and placeholders stop with them,
    and syncs, rotations, reminders and backups wait. Its audit sinks keep delivering;
  - its members are kept apart with it (docs/members.md), so a member's session and their tokens
    reach nothing while it's deleted, and its invites end. What members made follows the same
    rules as everything else: one-time shares end at the delete, syncs and the rest wait, and it
    all acts for them again only once a recovery brings their membership back;
  - `POST /v1/secrets/projects/{project}/recover` brings it back within the window (the operator,
    an admin of its secrets by their grant as it is now, or the person whose namespace it is while
    they were still one of its owners when it was deleted, so an owner can undo an admin's delete
    of their project; membership kept from the delete never lets anyone else in;
    `GET /v1/secrets/deleted` lists what the caller may recover, as do the dashboard's Home,
    "Recently deleted", and `roll secrets recover [project]`, which lists deleted environments
    under their own heading: `roll secrets envs recover <env>` brings one back). The workspace
    keeps a deleted project, its canvas and members apart for this (`deleted_projects`, at most
    91 days), and recovering brings them back.
    Recovering claims the project on the secrets side first (one write: a close on another node
    then finds nothing to close), then puts the workspace project back: 409 `name_taken` if its
    owner has made another project of that name since, and the claim is undone. Dynamic leases
    are issued afresh on the next read; managed links get new credentials at once (`rotated`,
    `rotation_failed`). The recovery is audited (`project.recover`);
  - after the window the sweeper closes the log, in one write that is its claim: a last row
    (`project.purge`) and a signed digest right after it, so the chain ends at a digest the way
    retention cuts it. Nothing is written after it (`audit` refuses a closed log). A head that
    isn't roll's isn't signed, so such a project isn't closed or purged: it's logged for the
    operator and asked again hourly. A project whose workspace project is back (a recovery that
    stopped halfway) is recovered instead. Once every audit sink has taken both rows, every row
    goes, then the project's data key and registries (its gateways too, their tokens revoked) once
    nothing it issued waits. Through the window a sink keeps delivering, the closing digest too,
    while whoever set it up managed the project when it was deleted (the only use of the kept
    membership besides bringing it back). **A sink still behind after the grace
    (`ROLL_SECRETS_PURGE_SINK_GRACE_HOURS`, 24 unless set) loses the rows it hadn't taken, the
    closing digest with them**; the purge logs a warning per sink with how many. After the closing
    digest it can't be recovered (410 `gone`).

**Suggested links.** `GET …/suggestions` lists each resource on the project's canvas with the
standard environments that neither link it nor have its usual keys at `/`, and those keys: the
provider's usual fields (a credential of the app's own, managed, wherever the product issues one:
a Postgres role, a bucket key, a Kafka user; never the shared password) under their usual names
(`DATABASE_URL`, `AWS_*`, `KAFKA_*`), prefixed with the resource's name when the canvas has two of a
kind. The overview offers each as one click to link it in all of them (a protected environment gets
a change request). Only roll can: it knows the canvas.

Which fields and modes each kind offers is in `GET …/links` (the catalogue of the project's
resources and their fields). The providers rolld registers are listed in `crates/rolld/src/secrets.rs`
and in the table below.

| Kind | Live fields | Issued (managed or dynamic) | Rotate the resource |
| --- | --- | --- | --- |
| `postgres` | `url`, `host`, `port`, `user`, `password`, `database` (option `branch`, default `main`): the branch's own role, never the project's superuser (below) | a role of its own, credential `role`: `role_url`, `role_user`, `role_password` (`CREATE ROLE … VALID UNTIL` through the console's query route; option `permission` `read` or `write`, the default; anything else is a 400 when the link is written, never a write role). A lease whose project or branch was deleted ended with it (its role was on that endpoint): its revocation answers so, the lease ends with a `lease.revoke` row saying what's gone, and the environment or project it belongs to purges | no |
| `redis` | `url`, `host`, `port`, `password`, `rest_url`, `rest_token` | no (ACL users don't survive an unload) | yes: a new password (`admin` and `reveal` on the database: it cuts every client using the old one) |
| `stream` | `bootstrap`, `security_protocol` | an API key, credential `key`: `username`, `password`, `properties` | no |
| `bucket` | `bucket`, `endpoint`, `region` | an access key limited to the bucket, credential `key`: `access_key_id`, `secret_access_key` (option `permission` `read`, `write`, the default, or `admin`; anything else is a 400 when the link is written). Revoking deletes the key only once roll storage shows it's one a link makes for that bucket (an account key limited to exactly that bucket, no IAM user): the route deletes any key of the account, the root's too | no |
| `nosql` | `cql`, `username`, `password`, `http_token`, `alternator` | no | yes: a new password (`admin` and `reveal` on the database, as Redis) |
| `queue` (a roll queues vhost, by name) | `host`, `port`, `vhost` | a user of its own on that vhost only, credential `user`: `url` (the AMQP URL with it), `username`, `password` (`PUT /v1/queues/users/{name}` with no tags, so no management sign-in, then `PUT /v1/queues/permissions/{vhost}/{name}`; option `permission` `read` (consume), `write` (publish and consume) or `configure`, the default: also declare and delete queues, exchanges and bindings). Rotating makes a new user and deletes the old one after the grace; revoking deletes it, which closes its connections. roll queues enforces no expiry of its own: a dynamic user lives until its lease is revoked | no (the vhost's own user is never readable: `…/credentials` shows a password once) |

**Who links a resource.** Writing a link takes `write` and `admin` on the key's folder, and, for a
resource of another of roll's products (`postgres`, `redis`, `stream`, `bucket`, `nosql`, `queue`,
`search`), what the link hands out on the resource itself, as roll-access decides that product's
own request for it (the resource resolved as the gate resolves one, a person's session with what
they own of the product, `LinkProvider::link_asks`). Being an admin of a folder, or of one
environment, isn't being anyone on the project's databases, so a token or an elevation limited to
`development` can't take production's owner URL into `development`. A link asks:

- `read` on the resource for a field that's no credential (a host, a port, a bucket's name);
- `reveal` for a credential, live or issued, as linking it to a roll apps service does;
- beside it, for an issued key that does more than read and write data: `write` for a bucket's
  `write` key and `admin` for its `admin` key (it configures and deletes the bucket); `write` for
  a search `append` key and `delete` for a `data` key (it deletes indices and sets lifecycle
  policies), as making that key on roll search asks.

A refusal is a 403 that names the actions and the product, never a value. The resource must also be
one the project stands for (`Workspace::trusts`), as for every link. The link keeps its writer
(`linked_by`, a person, never their token: `Caller::made_by`), and asks again of them, as they are
now, at every live read, every dynamic issue and every managed rotation, scheduled or asked: a
person while they can sign in and their session allows it (an admin account always), a person's
token as its person even once it ends, a token with no person by its own rules while roll-access
honours it, the operator always. A writer who left, was narrowed or whose token ended stops the
link: a live or dynamic key resolves to nothing, with a problem saying who linked it (never as the
operator for them), and a live one's part of its folder's digest moves to "lapsed" at once (the
resource isn't read for the digest either), so `roll run --watch`, syncs and every watcher see the
change; a managed one isn't rotated (`relink`, 409, and `rotation_failing`) and keeps its
last credential until someone who may links it again. A leak's rotation goes on regardless: ending
a leaked credential comes first. Health lists each such key (`link_lapsed`).

Secrets of one folder linked to the same resource and credential, with the same options, share
one issue: linking `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` gives one access key, and
rotating either rotates both, in one change. **A folder is one consumer.** Keys in another folder
that link the same resource get a credential of their own, so two roll apps services
(`/services/a` and `/services/b`) linking bucket `assets` hold different access keys. Rotating one
service's keys, or retiring its previous credential early (roll apps' `retire_previous_now`),
never touches the other's. The exception is a resource that has one credential per project
(a database outside roll with its two roles, a directory, Snowflake, MongoDB Atlas, an AWS IAM
user with its two key slots, and SaaS vendors that end or block another key: 409 in a second
environment). Its keys share the
credential across every folder of the environment, as before.

**Credentials shared across folders before this change** keep working as they are. Nothing is
reissued when roll starts. The next rotation of a key on one (scheduled, `…/rotate`, or roll apps')
splits it: it rewrites only that folder's keys, onto a new credential of their own. The old
credential stays live for the other folders. Each of them gets its own credential at its own
next rotation. The old credential is retired, with its grace, only once no key in the environment
holds it. So `retire_previous_now` for the first folder answers 404 (another key still holds
it), and the last folder's call ends it. Passes that rotate each credential once (scheduled
rotations, a renewed public certificate, a recovered project or environment) rotate every folder
that still holds the credential. **A leak** rotates every key on the leaked credential, in every
folder, because the leaked one has to end everywhere. Those keys share the new credential until
their next ordinary rotation splits them.

**A Postgres link never hands out the project's superuser.** A linked value goes to code, and a
superuser's `COPY … TO PROGRAM` is a shell in the compute, which reaches the other containers on
its network. Every credential of the link is one of two roles:

- **The live fields** `url`, `user` and `password` are the branch's own role (roll Postgres'
  app role, `POST /v1/projects/{id}/branches/{branch}/app-role`; named as the branch, with a
  password of its own). It's the owner of the app's database: it owns the schemas, tables,
  sequences, views, functions and types the superuser had made there, so migrations run as it. It
  isn't a superuser, can't make roles or databases, and holds none of the roles that run programs
  or read and write the server's files. The link asks roll Postgres for the role the first time
  one of those fields resolves on a branch that has none (the root branch included; that wakes
  the compute once), and reads the branch's `app_connection_uri` after that. `host`, `port` and
  `database` name no role and are read as before. **Rotating** the live link (`roll secrets
  rotate DATABASE_URL`, an admin's) gives the role a new password, which every environment
  linking the branch reads at once (the old one logs in no more). Like every live rotation
  (above), it's asked of the product as the caller:
  - **No roll apps service links the database** (or the link names a branch other than the
    root, whose role no service holds): roll Postgres' `POST …/app-role {"rotate": true}`
    (`Control::rotate_app_role`; `admin` on the project since #1585) sets a new one on the compute before
    roll keeps it. Sessions the old one opened stay until they end, and the answer says that
    anything else holding the old URL (a `roll run`, a script, a value someone exported)
    connects again with the new one.
  - **A roll apps service links it:** its `DATABASE_URL` is the same role, so the rotation is
    roll apps' own, `POST /v1/apps/services/{id}/links/postgres/{ref}/rotate`. So it needs
    `deploy` on the service as well as `admin` in the folder, and roll apps' audit log names the
    caller. It redeploys the service's environments with the new password, then ends the old
    one's sessions once nothing runs with it. Its answers come back as roll secrets': the
    deployments it made and whether they're live (a 202 there, a redeploy still going or
    waiting for an approval, is a rotation whose `warnings` say so); a 400 when several services
    link the database (it names them: unlink it from all but one), and a 409 when a redeploy
    failed, saying whether the old password is back.
  - **Refused (409)** when something of roll apps' runs with the role that it wouldn't
    redeploy: an environment with data of its own whose branch is the link's (roll apps rotates
    a service's link, never an environment's own branch), or roll apps running on other nodes
    of the deployment and not on the one that took the request (it can't ask which services
    link the database: rotate it through a node that runs roll apps). roll apps counts as
    running elsewhere while its notifier's lease is held: not expired, by a live member of the
    cluster. So a fleet that turned roll apps off everywhere goes straight to roll Postgres once
    that lease expires, and so does a node with no roll apps anywhere on its fleet.

  roll apps' own rotation of the link changes the same role, so a resolve reads the new one
  either way.
- **The issued fields** are a role made for the link (`roll_` and 12 letters and digits). It
  holds `pg_read_all_data`, so it reads every table whoever owns it. With `permission: write`
  (the default) it also holds `pg_write_all_data` and everything on the schema `public`, and
  it's a member of the branch's own role (its rights, not its name: `WITH INHERIT TRUE, SET
  FALSE`), so a migration can alter and drop the tables the app's role owns, and through that
  role's membership the ones `roll_owner` took over from a revoked role. Asking for a `write`
  role also asks roll Postgres for the branch's own role (made then, if the branch had none),
  which hands it whatever the superuser made in the app's schemas since. A `read` role asks for
  nothing: a database linked only to be read keeps its owner.

**A link from before this change switches by itself.** Live fields are read on every resolve, so
the next one answers with the branch's own role, and the app connects as the database's owner
instead of the superuser `roll` from its next deploy or restart. What that changes for it:

- Tables and other objects the superuser made in the app's schemas become the role's when it's
  first made, so the app reads, writes and migrates them as before. That one statement changes
  each table's owner, which waits for the table's lock, for 10 seconds at most: under a long
  transaction the resolve fails with nothing changed, and the next one tries again.
- `CREATE EXTENSION` works only for extensions Postgres marks trusted (`pgcrypto`, `citext`,
  `hstore`, `pg_trgm`, `uuid-ossp`…). An untrusted one is the operator's to create, with the
  project's own connection string or the dashboard's SQL editor.
- Nothing runs as a superuser: no `COPY … PROGRAM` or server-side `COPY` to and from files (the
  client's `\copy` and `COPY … FROM STDIN` work), no `pg_read_file`, no `CREATE ROLE`, `CREATE
  DATABASE`, `ALTER SYSTEM` or event triggers, and row security applies to it on tables it doesn't
  own (`BYPASSRLS` is off).
- What the superuser makes later (the dashboard's SQL editor, the project's own connection
  string) is the superuser's: the app's role can't read it until it's handed over (`ALTER TABLE …
  OWNER TO`, or `POST …/app-role` again, which hands over everything; a `write` role's next issue
  or rotation asks for that too). An issued role reads its rows either way, and a `write` role
  writes them.
- The `user` field is the role's name, no longer `roll`, and `password` is the role's own.
- The project's superuser connection string still works for whoever holds it (the operator, the
  dashboard). The link no longer reads it, but a deploy or a person that read `url` or `password`
  before this change has seen the superuser's password, and roll Postgres has no route that
  changes it yet: until it has one, that copy only ends with the project.

A Postgres role made for a branch also exists in branches made from it later
(roles live in the branch's data); it expires with `VALID UNTIL` either way. The branch's own role
does too, and a branch that gets a role of its own takes what its ancestors' roles owned in its
copy. The role gets a SCRAM-SHA-256
verifier, never the password itself, so a failing statement can't put it in the compute's log.
Revoking a role ends
its sessions and gives what it made (a migration's tables) to the database's owner role `roll_owner`
before dropping it, so revoking a credential never drops data. `roll_owner` (docs/permissions.md;
made here if no query has made it yet) can't log in and is never a superuser. Nothing a role made is
ever given to the project's superuser `roll`: a `SECURITY DEFINER` function, which every login may
call unless its maker said otherwise, would run as `roll` from then on. It runs as `roll_owner`
instead, which can't make roles, run programs (`COPY … PROGRAM`) or read the server's files. It does
own what revoked roles and writer queries made, so such a function can change those objects, which
its maker couldn't always. That's also why a revoked role's objects don't go to the branch's own
role: it owns the whole app, and such a function would run as it for a role that may only read.
The branch's own role is a member of `roll_owner` (roll Postgres grants it when it makes the role
after `roll_owner` exists, and a write-only query's SQL or this revoke grants it to the database's
owner otherwise), so those tables stay the app's to change, and a `write` role reaches them through
it. The provider's own SQL (making a role, renewing a lease,
revoking) runs as the superuser through the console's query route, under the database's
`search_path`, which the database's owner can set: each statement starts with `SET search_path =
pg_catalog, pg_temp`, so only the catalog's names resolve.
Renewing and revoking act on a lease's stored handle (a role and an endpoint), and check it
before any SQL runs: the role is `roll_` and exactly 12 lowercase letters and digits, as issued
(never `roll_owner`, a branch's own role or another role of roll's), and the endpoint is a
branch's of the linked database.

| `search` | `url`, `host`, `port`, `username` | a credential of its own with data access only (no keys or users; `"access": "data"`), or narrower with the options `permission` (`read`: searches and reads; `append`: adds to named data streams only, Elasticsearch flavor) and `names` (index names or patterns, a list or a comma-separated string; a data key on names gets none of the cluster's templates, pipelines or lifecycle policies); a key roll search doesn't say is the access and indices asked for, whatever else it says or if it says nothing, is deleted and refused, credential `key`: on an Elasticsearch cluster `api_key` (`Authorization: ApiKey …`), on an OpenSearch one an internal user, `user` (`<user>@<cluster>`, which the node routes) and `password`; a link to the field the cluster's flavor doesn't issue is refused when written, and switching a cluster's flavor carries no credential across (link the other fields again); an OpenSearch cluster's fields are offered and suggested under the names its clients read (`OPENSEARCH_URL`, `_HOST`, `_PORT`, `OPENSEARCH_USERNAME`/`_PASSWORD` for its user, `OPENSEARCH_CLUSTER` for the cluster's name); a dynamic one expires by itself 5 minutes after its lease | no (never the cluster's password) |

A link keeps its resource by the id it goes by for good. Search links written while the provider
still took a cluster's name are rewritten to the id at rolld's start (`Secrets::link_refs`,
`Secrets::rekey_links`, docs/search/architecture.md "Who sees a cluster"): only current versions,
in one write per project and name, audited as the operator's `link.rekey` with the keys it moved
(never a value), fingerprints kept. Rolling a key back to a version that names the cluster by
name is refused (400), as any link by a name is.

roll apps' services have a workspace kind (`service`, `svc_…`); they consume secrets (an app's
variables, `app:<svc>`) rather than issue credentials, so they have no link provider. Products
without a link provider yet (tasks) join by registering one. Queues have no owners, so a person's
project stands for a queue only when the person is an admin (`Workspace::trusts`), as for
Postgres, Redis, streams, buckets and NoSQL.

### Rotators

Some values live outside roll and still need rotating: a vendor's API key, a database roll doesn't
run. A **rotator** is a URL the project names (`POST …/rotators {name, url}`, `admin`; the answer
holds its signing secret, once; `roll secrets rotators add NAME`, the URL on stdin since it may
carry a token), and a link kind like a product's: a key linked to it in `managed`
mode (`{kind: "rotator", ref: "rot_…", field: "value", mode: "managed"}`, from the dashboard's Link
a resource too) gets its value from the rotator and then behaves as every managed link does. It
rotates every `rotate_days` or on demand, the old value is revoked after `grace_minutes`, keys of one
folder linked to the same rotator share one value, and a protected environment gets a change
request.

Each call is a POST from rolld's guarded client (HTTPS, a public address, no redirects), signed as
every roll webhook is (`X-Roll-Signature-256`, `X-Roll-Timestamp`, `X-Roll-Delivery`), with
`X-Roll-Rotator: <id>`:
- `{"action": "issue", "rotator", "label"}`: mint a new value; answer `{"value": "…", "handle": …}`
  (at most 96 KiB). `handle` is anything the endpoint needs to revoke that value later; it's kept
  as given (not sealed, like a product's credential handle), so it names the value, never holds it.
- `{"action": "revoke", "rotator", "handle"}`: retire it; any 2xx.
- `{"action": "test", "rotator", "handle", "value"}`, only to a rotator registered with `test: true`
  (`roll secrets rotators add NAME --test`, the dashboard's "Test each new value"): check the value
  it just issued works (a login with it, a harmless read) before roll serves it, as AWS Secrets
  Manager's `testSecret` step does. Any 2xx passes. Anything else, or no answer in time, fails it:
  roll revokes the new value at once (`revoke` with its handle, outside any transaction), the
  rotation fails with 409 `test_failed` and the old value stays current, untouched. A scheduled or
  asked rotation that fails so is on health (`rotation_failing`, with the endpoint's status) until
  one works, and audited as `secrets.rotator_test_failed` (the key and the reason, never the
  value). A first link to a rotator that tests fails the same way, and nothing's stored. Off by
  default, so a rotator registered before keeps its two calls.

The URL (which may carry a token) and the signing secret are sealed with the project's data key;
only the host is shown. An answer is read once, never logged, and never part of an error. A rotator
a key still links to can't be deleted, nor one with a retired credential still waiting out its
grace period (its revocation goes through the rotator).

A rotator is edited in place (`PATCH …/rotators/{id} {name?, url?, test?}`, the pencil, `roll
secrets rotators update ID [--name N] [--url] [--test true|false]`; a new URL is
checked as adding one is, and makes the caller the rotator's maker, as a new credential does for
every registration: see below) and its signing secret rotated (`POST …/rotators/{id}/rotate-secret`,
the key button, `roll secrets rotators rotate ID`): the new `whsec_…` is shown once and signs every call from then on. Put it in the
endpoint right away; a call the endpoint refuses in between fails, changes nothing (the value in
use stays) and is retried, as any failed rotation or revocation is.

### SaaS rotators

For the vendors below, roll speaks the vendor's own API, so there's no endpoint to write. A project
registers a vendor credential roll may issue and revoke keys with (`POST …/saas {name, vendor,
target, credential, credential_expires_at?}`, `admin`; `roll secrets saas add NAME --vendor sendgrid`, the credential on
stdin; Cognito takes none and acts as one of the project's AWS roles, below), and a key linked to it in `managed` mode (`{kind: "saas", ref: "sas_…", field: "secret" |
"id", mode: "managed"}`, from the dashboard's Link a resource too) gets a fresh vendor secret on
every rotation. It works as a rotator does: it rotates every `rotate_days` or on demand, and the
old key is revoked after `grace_minutes`. `secret` is the vendor's secret (masked) and `id` is
the key's or secret's id at the vendor (plain). Keys of one folder linked to the same
registration share one issue (of the environment, for a vendor that has one key per project): linking `TWILIO_API_KEY` to `id` and `TWILIO_API_SECRET` to `secret`
gives one Twilio key. Each rotation is `rotation.succeeded` on the events feed, and a scheduled one
the vendor refuses is `rotation.failed` (and `rotation_failing` in health), as for every managed key.

**Keys a vendor ends by itself rotate before that.** GitLab ends each token after `expires_days`,
Databricks after `lifetime_days`, SonarQube, Prisma Cloud and Paddle after `expires_days` when one is set, Entra a
password after Microsoft's two years, and Salesforce a staged consumer key and secret after 30
days (the first one after linking stays staged until the next rotation). A link to one
of those needs `rotate_days`, at most the lifetime less 14 days (half the lifetime below 28 days),
refused at link time otherwise (`gitlab ends these keys after 90 days: set rotate_days (at most
76)…`). The margin is health's `expiring` window: a rotation on schedule (a weekly `rotate_window`'s
wait included) replaces each key before health would warn of it, so `expiring` on such a key means
its rotation is late or failing. Each issued key carries the vendor's end as its `expires_at` (the
day GitLab ends the token, as that day starts in UTC; Databricks' `expiry_time`; Entra's
`endDateTime`, which a tenant's policy may make shorter than two years), so health lists it under
`expiring` two weeks before and `expired` after, like any dated key. A lifetime too short to rotate
in (one day) is refused at link time. Okta's client secrets, and the other vendors' keys, live
until revoked.

**The registered credential ends too.** A GitLab access token, an Entra client secret and a
Databricks token roll signs in with all have an end date of their own. Give it as
`credential_expires_at` (ms; `--credential-expires YYYY-MM-DD` on the CLI, "Credential expires" in
the dashboard; a date in the past is refused) and health lists the registration under `expiring`
two weeks before (`its gitlab credential expires 2026-12-03: after that roll can't issue or revoke
its keys`) and `expired` after, by name: never the credential. The list answers the date.

**Replacing the credential in place.** Before it ends, give the registration a new one: `PATCH
…/saas/{id} {credential?, credential_expires_at?, name?, retire_original?}` (`admin`; `roll secrets saas update
sas_… --credential-stdin --credential-expires 2027-12-31`, the credential on stdin; the key button,
"Replace credential", in the dashboard). A new credential is checked with the vendor exactly as
registering checks one (below), outside any transaction, then sealed bound to the registration's
vendor and target and swapped in by one write. One the vendor refuses is a 400 that changes nothing:
the old credential stays in use. Keys linked to the registration keep working, and every issue and
revocation from then on (a retired key's, after its grace period, included) uses the new one. The
vendor and target never change in place: another account is another registration. A new credential
without `credential_expires_at` has no end date (the old date was the old credential's); `null`
clears the date. Each change is one `saas.update` row in the audit log naming what changed (name,
credential, credential expiry, retire_original), never the value. It's not an event on the feed: `access.changed` is
about who may change what (an environment's protection, a folder's policy), and nothing else fits.

Registering checks the credential with the vendor first, read only, so a credential the vendor
refuses, or one that can't manage keys, is refused at once (400, naming the vendor and the status)
instead of at the first rotation:
- SendGrid: `GET /v3/scopes`, which must include `api_keys.create` and `api_keys.delete`;
- Twilio: one page of the account's keys;
- Okta: the app's secrets;
- Entra: sign in, then the application;
- Auth0: sign in, then the client;
- GitLab: one page of the project's or group's access tokens (listing them takes the role that
  makes them);
- OpenAI: one page of the project's service accounts;
- Datadog: one page of the API keys, or of the credential's user's application keys;
- Cloudflare: the template token (read as each rotation will);
- Databricks: the identity's tokens (`GET /api/2.0/token/list`);
- Confluent: one page of the owner's API keys;
- SonarQube: the credential's user's tokens (`GET /api/user_tokens/search`);
- Jenkins: `GET /whoami/api/json`, which must name `user` (Jenkins answers it for anyone);
- Salesforce: signing in, the app's consumers (`GET …/apps/oauth/credentials/{app_id}`; the
  credential's own app is refused, as rotating it would end roll's credential) and the consumer's
  staged sets;
- Prisma Cloud: signing in (`POST /login`), then the access keys (`GET /access_keys`);
- Cognito: no credential; the app client's secrets (`ListUserPoolClientSecrets`), as the
  project's AWS role with the session every rotation takes (below);
- Paddle: the key's own rotations (`GET /api-keys/{api_key_id}/rotations`, made with the key,
  which needs no permission and activates nothing); the key must be the one `api_key_id` names.

| `vendor` | `target` | `credential` | Issue | Revoke |
| --- | --- | --- | --- | --- |
| `sendgrid` | `{scopes?: string[]}` (none: full access) | an API key that may manage API keys | `POST https://api.sendgrid.com/v3/api_keys {name, scopes?}` (Bearer) → `api_key`, `api_key_id` | `DELETE /v3/api_keys/{id}` |
| `twilio` | `{account_sid: "AC…"}` | the Auth Token, or a main API key as `SK…:secret` | `POST https://api.twilio.com/2010-04-01/Accounts/{sid}/Keys.json`, form `FriendlyName` (basic auth) → `sid`, `secret` | `DELETE …/Keys/{sid}.json` |
| `okta` | `{domain: "acme.okta.com", app_id}` | an API token (`SSWS`) that may manage the app | `POST https://{domain}/api/v1/apps/{app_id}/credentials/secrets` → `id`, `client_secret` | `POST …/secrets/{id}/lifecycle/deactivate`, then `DELETE …/secrets/{id}` |
| `entra` | `{tenant, client_id, object_id}` | a client secret of `client_id`, an app with `Application.ReadWrite.OwnedBy` that owns `object_id` (or `Application.ReadWrite.All`) | a client credentials token at `https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token` (scope `https://graph.microsoft.com/.default`), then `POST https://graph.microsoft.com/v1.0/applications/{object_id}/addPassword {passwordCredential: {displayName}}` → `keyId`, `secretText` | `POST …/removePassword {keyId}` |
| `auth0` | `{domain: "acme.us.auth0.com", client_id, app_client_id}` | the client secret of `client_id`, a machine-to-machine app of the Management API with `update:client_keys` | a client credentials token at `https://{domain}/oauth/token` (audience `https://{domain}/api/v2/`), then `POST https://{domain}/api/v2/clients/{app_client_id}/rotate-secret` → `client_secret` (`id` is the app's client id) | nothing |
| `gitlab` | `{host?: "gitlab.com", project: "123" \| "group/project"` or `group: "456" \| "group", scopes: ["read_api", …], access_level?: 10-40 (50 for a group; default 40), expires_days?: 1-400 (default 365)}` | an access token with the `api` scope of a Maintainer or Owner of the project or group | `POST https://{host}/api/v4/{projects\|groups}/{id}/access_tokens {name, scopes, access_level, expires_at}` (`PRIVATE-TOKEN`) → `id`, `token` | `DELETE …/access_tokens/{id}` |
| `openai` | `{project_id: "proj_…"}` | an organization Admin API key | `POST https://api.openai.com/v1/organization/projects/{project_id}/service_accounts {name}` (Bearer) → `id`, `api_key.value` (`id` is the service account's) | `DELETE …/service_accounts/{id}` (the account and its key) |
| `datadog` | `{site?: "datadoghq.com", key: "api" \| "application", scopes?: string[]}` (scopes for application keys only; none: the user's permissions) | `<API key>:<application key>`, the application key allowed to manage the kind that rotates (`api_keys_write`, or `user_app_keys`) | `POST https://api.{site}/api/v2/api_keys` or `…/current_user/application_keys` `{data: {type, attributes: {name, scopes?}}}` (`DD-API-KEY`, `DD-APPLICATION-KEY`) → `data.id`, `data.attributes.key` | `DELETE …/api_keys/{id}` or `…/current_user/application_keys/{id}` |
| `cloudflare` | `{account_id?, template}` (no `account_id`: the user's tokens) | an API token that may manage API tokens (`API Tokens Write` on the user or the account) | `GET https://api.cloudflare.com/client/v4/{user\|accounts/{account_id}}/tokens/{template}`, then `POST …/tokens {name, policies, condition?}` with the template's policies (permission groups by id) and condition (Bearer) → `result.id`, `result.value` | `DELETE …/tokens/{id}` |
| `databricks` | `{host: "dbc-a1b2c3d4-e5f6.cloud.databricks.com", lifetime_days?: 1-730 (default 90)}` | a personal access token of the identity whose tokens rotate (a service principal's, ideally) | `POST https://{host}/api/2.0/token/create {comment, lifetime_seconds}` (Bearer) → `token_value`, `token_info.token_id` | `POST /api/2.0/token/delete {token_id}` |
| `confluent` | `{owner: "sa-…" \| "u-…", resource?: "lkc-…", environment?: "env-…"}` (no `resource`: a Cloud API key) | a Cloud API key as `KEY:SECRET` that may manage `owner`'s keys (OrganizationAdmin, or AccountAdmin of the owner) | `POST https://api.confluent.cloud/iam/v2/api-keys {spec: {display_name, owner: {id}, resource?: {id, environment?}}}` (basic auth) → `id` (the key), `spec.secret` | `DELETE …/api-keys/{id}` |
| `sonarqube` | `{host?: "sonarcloud.io" \| a SonarQube Server's host, kind?: "user" (default) \| "global_analysis" \| "project_analysis", project?: the project's key (project_analysis only), expires_days?: 1-730}` (analysis tokens on a Server only) | a user token of the user whose tokens rotate (for analysis tokens, one who may run analysis there) | `POST https://{host}/api/user_tokens/generate`, form `name, type, projectKey?, expirationDate?` (the token as basic auth's login) → `token` (`id` is the name roll gave it) | `POST …/api/user_tokens/revoke`, form `name` |
| `jenkins` | `{host: "ci.example.com", user}` | an API token of `user` (Jenkins lets only a user make their own) | `GET https://{host}/crumbIssuer/api/json` (none on a 404), then `POST https://{host}/user/{user}/descriptorByName/jenkins.security.ApiTokenProperty/generateNewToken`, form `newTokenName`, with the crumb (basic auth `user:token`) → `data.tokenUuid`, `data.tokenValue`; then `GET /whoami/api/json` with the new token, which must name `user` | the crumb, then `POST …/ApiTokenProperty/revoke`, form `tokenUuid` |
| `prismacloud` | `{api: "api.prismacloud.io" \| another of Prisma Cloud's API hosts, service_account, prisma_id?, expires_days?: 1-730}` | a System Admin's access key as `ACCESS_KEY_ID:SECRET` | `POST https://{api}/login {username, password, prismaId?}` → `token`, then `POST https://{api}/access_keys {name, serviceAccountName, expiresOn?}` (`x-redlock-auth`) → `id`, `secretKey`; then `POST /login` with the new key | `DELETE …/access_keys/{id}` |
| `paddle` | `{api_key_id: "apikey_…", expires_days?: 1-730}` | the rotatable API key itself (`pdl_live_apikey_…`, or `pdl_sdbx_apikey_…` for the sandbox) | self-rotating: `POST https://{api.paddle.com \| sandbox-api.paddle.com}/api-keys/{api_key_id}/rotations {grace_period_seconds, new_key_expires_at?}` with the key (Bearer) → `data.new_key` (kept as the registration's credential), then `GET …/rotations/{id}` with the new key (`id` is `api_key_id`) | nothing: Paddle ends the old secret `grace_period_seconds` after the new one is first used |
| `cognito` | `{region: "eu-west-1", user_pool_id: "eu-west-1_…", client_id, aws_role: "awr_…"}` (a confidential app client, and the project's AWS role roll acts as) | none: a session of `aws_role` | `ListUserPoolClientSecrets {UserPoolId, ClientId}`, then `AddUserPoolClientSecret {UserPoolId, ClientId}` at `https://cognito-idp.{region}.amazonaws.com/` (AWS JSON 1.1, SigV4 with the session) → `ClientSecretDescriptor.ClientSecretId`, `.ClientSecretValue`, which Cognito generates (`id` is `client_id`) | `DeleteUserPoolClientSecret {UserPoolId, ClientId, ClientSecretId}` |
| `salesforce` | `{domain: "acme.my.salesforce.com", app_id: "0xI…", consumer_id}` (a local external client app and its OAuth consumer) | another external client app's consumer key and secret as `KEY:SECRET`, with the client credentials flow and a run-as user that may manage the app's OAuth credentials | `POST https://{domain}/services/oauth2/token` (client credentials), then any set still staged promoted (below), then `POST https://{domain}/services/data/v65.0/apps/oauth/credentials/{app_id}/{consumer_id}/staged` (Bearer) → `key` (`id`), `secret`, `expirationDate` | a set never promoted: `DELETE …/staged/{staged id}`; the consumer's credential: `PATCH …/staged/{the next set} {command: "rotate"}`, which promotes the next set and ends it |

- **Auth0 has no grace period.** `rotate-secret` replaces the app's secret at once: the old one
  stops working the moment roll rotates, whatever `grace_minutes` says, so services must pick up
  the new value right away. `domain` is the tenant's Auth0 domain, not a custom domain (the
  Management API's audience names it), and `app_client_id` can't be the app roll signs in as.
- **One environment per Okta or Auth0 registration.** Auth0 keeps one secret per app and Okta two,
  so a second environment linking the same registration is refused (409 `in_use`): register the
  app once per environment, or link one environment. Okta also refuses a new secret while the app
  already has two; a rotation then fails and shows in health.
- Entra passwords get Microsoft's default lifetime (two years, or less where the tenant's policy
  says): a link rotates within 716 days, and each key's `expires_at` is the `endDateTime` Microsoft
  answered.
- **GitLab tokens are made new, not rotated in place.** GitLab's rotate endpoint
  (`POST …/access_tokens/{id}/rotate`) revokes the old token the moment it answers, so every
  consumer still holding it would fail until it reloads. roll makes a new token with the same
  scopes and role instead, and revokes the old one after `grace_minutes`, as for every other
  vendor. Each token is a new bot member of the project or group, which GitLab removes with the
  token. A token expires after `expires_days` (GitLab needs a date; an instance may cap it lower
  than 365): a link's `rotate_days` is at most `expires_days` less 14 (351 by default). `host` is a
  hostname (no IP literal, no port).
- **OpenAI keys belong to service accounts.** Each rotation adds a service account to the project
  and keeps its key; revoking deletes the account, which ends the key. For a key that leaked,
  rotate it, then end the retired key's lease (`DELETE …/leases/{id}`, or Revoke in the
  dashboard's leases) to delete the old account at once instead of after the grace period.
- **Datadog's site is one of its own:** `datadoghq.com`, `us3.datadoghq.com`, `us5.datadoghq.com`,
  `datadoghq.eu`, `ap1.datadoghq.com`, `ap2.datadoghq.com` or `ddog-gov.com`; the API is
  `api.<site>`. Application keys belong to the user (or service account) whose application key is
  in the credential.
- **Cloudflare tokens are made new, not rolled.** Cloudflare's roll (`PUT …/tokens/{id}/value`)
  keeps a token's policies but ends its old value the moment it answers, which breaks every
  consumer still holding it, as GitLab's rotate would. roll makes a new token instead, copying the
  policies and conditions of `template` (a token you keep for that, which may be disabled; edit
  it in Cloudflare and the next rotation follows), and deletes the old one after `grace_minutes`.
  A template roll can't read, or one without policies, fails the rotation (`rotation.failed`).
- **Databricks: personal access tokens, not OAuth secrets.** Every Databricks workspace on every
  cloud takes them, and every consumer (the CLI, SDKs, JDBC/ODBC, `DATABRICKS_TOKEN`) uses one
  as is; a service principal's OAuth secret is account-level, and each consumer must exchange it
  for a token. A new token belongs to the credential's identity, so register a service principal's
  token. Each lasts `lifetime_days` (a workspace may cap it lower): a link's `rotate_days` is at
  most `lifetime_days` less 14 (76 by default). `host` is a hostname (no IP literal, no port).
- **Confluent: link `CONFLUENT_API_KEY` to `id` and `CONFLUENT_API_SECRET` to `secret`.** They
  share one key, and a new one can take a moment to work on a cluster: keep `grace_minutes` above
  a few minutes.
- **SonarQube revokes by name.** Each token gets a name of its own (the key's label and a random
  suffix), which is its `id`. User tokens rotate on SonarQube Cloud (`sonarcloud.io`, the default
  `host`) and on a SonarQube Server; global and project analysis tokens on a Server only. Tokens
  are the credential's user's. With `expires_days`, each token ends after that many days (as that
  day starts in UTC; a server may cap it lower), so a link's `rotate_days` is at most
  `expires_days` less 14; without it, a token lives until revoked unless the server's maximum
  lifetime ends it. `host` is a hostname (no IP literal, no port).
- **Jenkins: a new token is checked before it's kept.** roll signs in with the new token
  (`whoami` must name `user`) before it stores it, so the old one is revoked after
  `grace_minutes` only once its replacement is known to work. A new token that doesn't sign in is
  revoked at once, and the rotation fails with the old token in place (`rotation.failed` for a
  scheduled one). Every POST carries the controller's CSRF crumb when it issues one. The
  credential is an API token, not a password: Jenkins exempts requests signed with an API token
  from its session-bound crumb check. `host` is a hostname (no IP literal, no port; a controller
  under a path prefix isn't supported yet).
- **Salesforce ends the old key when the new one is promoted.** Salesforce keeps one consumer key
  and secret per external client app consumer, plus one staged set beside it; both sign in until
  the staged set is promoted (`{command: "rotate"}`), which ends the old one at once. So a rotation
  stages a new set, and revoking the old key after `grace_minutes` promotes it: the grace period is
  real, and the old key ends with it. The key changes too: link `SALESFORCE_CLIENT_ID` to `id` and
  `SALESFORCE_CLIENT_SECRET` to `secret`. A staged set that isn't promoted ends after 30 days, and
  the first key after linking stays staged until the next rotation, so a link needs `rotate_days`
  of 16 at most. That rotation promotes it first, which ends the consumer's credential from before
  roll; so does a rotation inside the last grace period, cutting that grace short. One environment
  per registration. Revoking a key that is the consumer's credential with nothing staged (a link
  removed) stages a set roll doesn't keep and promotes it. The org must allow access to External
  Client App consumer secrets via REST API (otherwise the staged set is deleted and the rotation
  fails); only local external client apps (not packaged ones or connected apps) have staged
  credentials. The credential must be another app's, as rotating the app roll signs in with would
  end its own credential. `domain` is a hostname (no IP literal, no port).
- **Prisma Cloud: access keys of a service account, checked before they're kept.** The credential is
  a System Admin's access key (only an admin makes keys for a service account); each rotation adds
  an access key to `service_account`, signs in with it, and deletes the old one after
  `grace_minutes`. A new key that doesn't sign in is deleted at once, and the rotation fails with
  the old key in place. A service account has two access keys at most, so one environment per
  registration, and a rotation inside the last grace period fails (`already_have_two_access_keys`)
  until the old key is deleted. Each key has a name of its own (Prisma Cloud refuses a name it has).
  With `expires_days`, each key ends after that many days and a link's `rotate_days` is at most
  `expires_days` less 14. `api` is one of Prisma Cloud's API hosts (`api.prismacloud.io`,
  `api2.prismacloud.io`, `api3.prismacloud.io`, `api4.prismacloud.io`, `api.anz.prismacloud.io`,
  `api.eu.prismacloud.io`, `api2.eu.prismacloud.io`, `api.gov.prismacloud.io`, `api.prismacloud.cn`,
  `api.ca.prismacloud.io`, `api.sg.prismacloud.io`, `api.uk.prismacloud.io`,
  `api.ind.prismacloud.io`, `api.jp.prismacloud.io`, `api.fr.prismacloud.io`,
  `api.id.prismacloud.io`); `prisma_id` picks the tenant for a key that reaches more than one. Link
  `PRISMA_CLOUD_ACCESS_KEY` to `id` and `PRISMA_CLOUD_SECRET_KEY` to `secret`.
- **Paddle's keys rotate themselves (Paddle's model).** Paddle's API can't make, list for another
  key, or revoke an API key: a rotatable key can only rotate itself, called with itself, and the old
  secret ends on Paddle's schedule. So the registration's credential is the key itself, the one your
  services use, and the key it names (`api_key_id`) is the one that rotates: register a key made
  with "rotatable" on, and register it once. Linking rotates it at once. Each rotation is made with
  the key the registration holds, and the new secret replaces it there before anything else (from
  Paddle's answer on, it's the key every later rotation needs, whatever happens to this one); roll
  then makes one request with the new secret, which checks it and, as Paddle takes a secret's first
  use as its activation, starts the old secret's grace: `grace_period_seconds` is the link's
  `grace_minutes`, and Paddle keeps an old secret a day at most, so a link with `grace_minutes` over
  1440 is refused. Two rotations at once would undo each other at Paddle (a new rotation cancels a
  pending one), so one claims the registration (409 for the other, for five minutes at most if its
  node stops), and holds it until the new secret is stored in the key, not only until Paddle has
  answered. A rotation that read the key before another's was stored, and rotated after it (from
  the secret that one stored), finds the key moved on when it comes to store its own; for most
  vendors that's a lost race and its credential is revoked, but Paddle ends the secret it rotated
  from, so its new secret, the newest and the only one that keeps working, is stored over the
  other's. It replaces only that: if the key's link or value changed since for another reason (a
  person re-linked it, or set a value by hand), the rotation is stale (409) and leaves it alone. The key's id never changes (`id` is `api_key_id`). With `expires_days`, each new
  secret gets `new_key_expires_at` that many days ahead, and a link's `rotate_days` is at most
  `expires_days` less 14; without it, each keeps the key's own expiry, which the registration's
  `credential_expires_at` can give health. One environment per registration: the registration is one
  key.
  - **What roll can't do for a Paddle key:** revoke it. A retired secret isn't revoked after the
    grace period, only its lease ends (`revoked … (a saas credential can't be ended early: it
    works until it expires)`): Paddle ends it, `grace_minutes` after the new one was first used.
    A secret that leaks while it's in that grace (an old version's value) works until Paddle's end,
    a day at most, whatever roll does; deleting its lease changes nothing at Paddle. To end a key at
    once, revoke it in Paddle's dashboard (which ends rotation too: a revoked key can't rotate) and
    register a new one.
  - **`leaks.rotate` for a Paddle key** (managed, the current secret leaked): roll rotates it with
    `grace_period_seconds: 0` and activates the new secret at once, so the leaked one stops working
    as the rotation completes (Paddle's atomic rotation), `rotation.succeeded` with `via: leak`.
    Whoever holds the leaked secret can rotate the key too (Paddle lets any holder). If they
    rotate it and use their new secret before roll rotates, roll's secret ends with its grace and
    roll's rotations fail (`paddle answered 401`): revoke the key in the dashboard and register a
    new one.
  - A backup holds the key as it was then: a restore of an older backup brings back a secret Paddle
    has ended. Replace it (`PATCH …/saas/{id} {credential}`) after such a restore.
- **Cognito: app client secrets, through the project's AWS role.** A confidential user pool app
  client keeps up to two client secrets
  ([`AddUserPoolClientSecret`](https://docs.aws.amazon.com/cognito-user-identity-pools/latest/APIReference/API_AddUserPoolClientSecret.html),
  [`ListUserPoolClientSecrets`](https://docs.aws.amazon.com/cognito-user-identity-pools/latest/APIReference/API_ListUserPoolClientSecrets.html),
  [`DeleteUserPoolClientSecret`](https://docs.aws.amazon.com/cognito-user-identity-pools/latest/APIReference/API_DeleteUserPoolClientSecret.html)),
  and they take turns as an IAM user's access keys do ("AWS"): each rotation lists the client's
  secrets, adds one Cognito generates, and deletes the one it replaces after `grace_minutes` (at
  once after a leak, with `leaks.rotate`; with both slots full, a leak's rotation deletes roll's
  current, compromised secret first to make room, so the client's original stays and the rotation
  isn't blocked). Only a leak's: a link configured with `grace_minutes` 0 adds first and deletes
  the secret it replaces once the new one is stored, so with both slots full it's the 409 below (or
  `retire_original`) as for any grace, never a deleted secret with no replacement. The registration stores no credential (one sent is a
  400): roll acts as `aws_role`, one of the project's AWS roles (`…/aws-roles`, either trust), and
  only while whoever registered the role may still manage the project, as for the rotator itself.
  Each call takes a session of its own named `roll-cognito-<rotator id>` (a trust policy's
  `sts:RoleSessionName` condition can take `roll-cognito-*`), with an inline session policy that
  allows only `cognito-idp:ListUserPoolClientSecrets`, `AddUserPoolClientSecret` and
  `DeleteUserPoolClientSecret` on `arn:aws:cognito-idp:{region}:{the role's account}:userpool/{user_pool_id}`,
  so the role's own policy needs those three on the pool and nothing it allows besides reaches
  roll's sessions. Requests go to Cognito's regional host, `cognito-idp.{region}.amazonaws.com`,
  never a URL the registration names; `region` is a commercial AWS region and `user_pool_id` must be
  in it. Otherwise a client with two secrets already is refused (409 `in_use`, naming
  `--retire-original`), never pruned, unless the registration has `retire_original`: a client starts with the secret
  Cognito made with it, so linking adds roll's beside it, and the next rotation fails until that
  first one is deleted once your apps use roll's (`aws cognito-idp
  delete-user-pool-client-secret`), as it does inside the last grace period. One environment per
  registration.
  - **`retire_original`, the opt-in to delete the original.** Off by default: roll never deletes a
    secret it didn't make. With it (`POST …/saas {…, retire_original: true}`, `roll secrets saas
    add … --retire-original`, `PATCH …/saas/{id} {retire_original}`, `roll secrets saas update
    sas_… --retire-original` / `--no-retire-original`, the Terraform attribute, the dashboard's
    checkbox), a rotation that finds both slots full deletes the one secret that isn't roll's
    current one, and only when the stored current value is roll's own (its `secret_id` is one of
    the two Cognito lists) and its grace period has passed since roll issued it; earlier, it's the
    409, saying how long to wait. A leak's rotation never deletes the original (above). This is
    the only way roll deletes a secret it didn't make. Then it adds the new secret, and
    roll's previous one is deleted after the grace period as usual. Only the registration's maker
    (`created_by`) turns it on, while they may still manage the project, as every rotation checks
    (403 for anyone else; any admin turns it off). Turning it on or off is in the registration's
    `saas.add` or `saas.update` audit row, and each deletion is a `saas.retire_original` row naming
    the secret's id, the client and the maker. A restored backup's registration has it off. Link `COGNITO_CLIENT_SECRET` to `secret` and `COGNITO_CLIENT_ID` to `id` (the
  client's id, which doesn't change). The role can't be deleted while a Cognito rotator uses it,
  and the registration's credential can't be replaced (another role is another registration).

Vendors that AWS Secrets Manager's managed external secrets cover and roll doesn't, and why (only
public APIs that make, check and end a credential are built):
- **Netskope** (REST API v2 service account tokens): Netskope documents no API to make or
  regenerate a token; a service account's token is generated again in the admin console only.
- **Cisco Security Cloud Control** (API keys): the value that would rotate is the key's OAuth
  refresh token, which every consumer must spend at the same endpoint to get an access token, and
  Cisco says to always use the refresh token from the most recent refresh. roll and the services
  would race over one token, and Cisco has no API to make a second key or to end a token.
- **Palo Alto Networks' self-rotating tenant API key** (AWS's `PaloAltoApiKey`): AWS doesn't name
  the product, and no Palo Alto API documents a key that makes its own replacement (Cortex's
  `api_keys/generate` can't be called with a key it made). roll rotates Prisma Cloud's access keys
  instead (above), which Palo Alto's public API makes, checks and deletes.

Requests go out from rolld's guarded client, as a rotator's calls do: HTTPS to a public address, no
redirects, a 15-second timeout, at most 64 KiB of answer. The hosts are the vendors' own, except
Okta's and Auth0's tenant domains, a self-managed GitLab's host, a Databricks workspace's host, a
SonarQube Server's host, a Jenkins controller's host and a Salesforce org's My Domain host, which must be hostnames (no IP literal, no port) and then pass the same guard; Datadog's site and Prisma Cloud's API host must be one of their documented ones, and Paddle's host follows from the key (`api.paddle.com`, or `sandbox-api.paddle.com` for a sandbox key), and Cognito's from the pool's region (`cognito-idp.{region}.amazonaws.com`). The credential is sealed with the project's data key, bound to the registration's
id, vendor and target, so a row pointed at another host no longer opens; it's never answered,
logged or audited, and the list shows the vendor and target only. A vendor's answer is never part
of an error: errors name the vendor, the step and the status (`okta answered 401 issuing a key`;
Cognito's add AWS's error code, `cognito answered 400 (LimitExceededException) adding a client secret`).
A key the vendor no longer has (404) counts as revoked. Deleting a registration is refused while a
key links to it or a retired key waits out its grace period, as with rotators.

### Databases outside roll

A Postgres, MySQL, SQL Server, ClickHouse, RabbitMQ, Redis, MongoDB, Elasticsearch, OpenSearch, Cassandra or ScyllaDB server roll doesn't run (Amazon RDS, Supabase, Neon, PlanetScale, ElastiCache, Upstash, Elastic Cloud, Amazon OpenSearch Service, a server of the customer's own)
has its logins rotated by roll itself, with no rotator to write, as Infisical's secret rotation
does, and issues a login per lease, as Vault's database engine does. A project registers it
(`POST …/outside-databases {name, url, roles?, group?, ca?}`, `admin`; `roll secrets databases add
NAME --role a --role b --group g`, the URL on stdin): `url` is an admin connection
(`postgres://admin:…@host:5432/db`, `mysql://admin:…@host:3306/db`,
`sqlserver://admin:…@host:1433/db`, `clickhouse://admin:…@host:8443/db`,
`rabbitmq://admin:…@host:15671/vhost`, `elasticsearch://admin:…@host:9200`,
`opensearch://admin:…@host:9200` or `cassandra://admin:…@host:9142/keyspace`, a user that may alter both
roles and create roles in the group), sealed with the project's data key like a rotator's (only `host:port` is shown); `roles` are
two login roles that take turns (managed links); `group` is a role whose grants dynamic logins get;
one or both. `ca` is the server's CA certificates (PEM) when the system's don't cover it (RDS).
Registering connects once and checks the roles exist (and can log in).

The admin credential rotates too, as Vault's `rotate-root` does (`POST …/outside-databases/{id}/rotate-admin`,
`roll secrets databases rotate-admin ID`, or the key button in the dashboard): roll sets a password
nobody chose on the user the admin URL logs in as (`ALTER ROLE CURRENT_USER`, MySQL's
`ALTER USER CURRENT_USER()`, SQL Server's `ALTER LOGIN`, Redis' `ACL SETUSER`, MongoDB's
`updateUser`, ClickHouse's `ALTER USER`, RabbitMQ's user API, Elasticsearch's
`_security/user/_password` as that user, OpenSearch's account API with the URL's password as the
current one, Cassandra's and ScyllaDB's `ALTER ROLE` on the URL's role, hashed where the server
takes it, then up to 5 s until the new password logs in past Cassandra's credentials cache; any
other URL is refused, never tried as Postgres) and keeps it sealed, so after it
nobody knows the admin password but roll. Whatever else uses that admin login breaks: give roll
an admin of its own. Redis' `default` user is refused (its password is every client's
`requirepass`), and so is a Redis server that can't keep an ACL change across a restart. The new
URL is stored before the server changes; a rotation whose answer is lost keeps whichever password
logs in, an interrupted one is finished on the next use, and an unfinished one is dropped only
once the stored URL is shown to log in, so roll never forgets the only working password. A
registration moves to another server (host or engine) only once no key links to it and no lease
is live: its logins are on the old one. A
registration is edited in place (`PATCH …/outside-databases/{id} {name?, url?, ca?}`, `roll
secrets databases set ID --name … --url < new-url`): a new URL is connected to and checked as
registering checks it before it's kept, and links, their roles and their leases carry on.

It's the link kind `outside_database` with fields `username` and `password`, one credential
(`login`), `managed` or `dynamic`.

**Managed** (two roles taking turns): each issue (linking, every `rotate_days`, `…/rotate`) gives the role not
handed out last a new 40-character password and hands it out, so the role in use keeps working
until its grace period ends; then its password is replaced by one nobody knows. Each role's
generation is kept with the database and carried in the credential's handle, so a retirement that
ends after the same role was handed out again does nothing. An issue never takes a busy role: the
one a stored credential uses, one an unrevoked lease still covers (the previous login in its
grace), or one another issue or retirement is changing (each holds its role for two minutes at
most), all worked out in the write that claims it. So two rotations racing (two nodes' sweepers, a
person and the schedule) can't reset the login in use; rotating again within the grace period is
a 409 until it ends. A rotation the server refuses changes nothing, and a role whose handout is
retired (its grace ended, or the write that issued it failed) is free again.
The two roles serve one credential, so a database is linked in one environment only (409 elsewhere;
a link provider says so with `exclusive()`): give staging and production a pair of roles each.

**Dynamic** (a login per lease): each resolve creates `roll_<random>` with `CREATE ROLE … LOGIN
PASSWORD <verifier> VALID UNTIL <lease end + 5 min> IN ROLE <group>`, so it has the group's grants
and the server refuses it after the lease even if roll is down; the username and password keys share
it. Renewing the lease moves `VALID UNTIL`. Ending it (expiry, `DELETE …/leases/{id}`) ends the
login's sessions where the admin may (`pg_signal_backend`) and drops the role; a role that owns
something the app made (a table) is kept, unable to log in (`NOLOGIN`, `VALID UNTIL '-infinity'`), for
the customer to reassign. Dynamic links work in any number of environments.

rolld connects the way it fetches anything a tenant chose: it resolves the host itself, refuses a
private address (`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE` allows them for local development), and connects
to the address it checked. The URL may set `sslmode` and little else (no socket paths, several
hosts or `sslrootcert` files); TLS is required (`prefer` is treated as `require`, certificates are
verified) and `sslmode=disable` works only where private addresses do. The new password goes as a
SCRAM-SHA-256 verifier (`ALTER ROLE … PASSWORD 'SCRAM-SHA-256$4096:…'`), so neither the connection
nor the server's statement log ever holds it. One project can't register the same role on one host
twice (the two would undo each other's passwords), and a database a key links to, or with a
retired password still to replace, can't be deleted.

**MySQL** works the same way through the same guards (`mysql://…`; the URL may set `ssl-mode` and
nothing else; TLS verified against the URL's host, never a socket). Accounts are `'<name>'@'%'`:
rotation is `ALTER USER … IDENTIFIED BY` (the password in the statement, over TLS; MySQL rewrites it
out of its logs), and a dynamic login is `CREATE USER`, `GRANT <group>` and `SET DEFAULT ROLE
<group>`. MySQL has no `VALID UNTIL`, so a dynamic login lasts until roll ends its lease (renewing
changes nothing on the server); ending it kills its sessions where the admin may
(`CONNECTION_ADMIN`) and drops the account.

**Redis** (`rediss://user:password@host:6379`, ACL users; `redis://` only where private addresses
are allowed; no path or settings). Passwords go as `#<sha256>` (`ACL SETUSER <role> resetpass
#…`), so the server never sees one. Redis has no roles, so `group` names a template user (off, no
password) whose rules a dynamic login copies: `ACL SETUSER roll_… reset on #… <its commands, keys
and channels>`; a template with selectors is refused. Ending the lease is `ACL DELUSER`, which also
closes the user's connections; Redis has no expiry for a user, so a dynamic login lasts until roll
ends its lease. Every change is kept across a restart the way the server keeps its users: `ACL
SAVE` with an ACL file (a failure fails the change, or a restart would bring back a retired
password), else `CONFIG REWRITE` where there's a config file.

**MongoDB** (`mongodb+srv://user:password@cluster.example.net` or
`mongodb://user:password@host1,host2/?tls=true&authSource=admin`; `tls=true` is required unless
private addresses are allowed, and the URL may carry what Atlas-style strings do, nothing else)
works on a replica set or sharded cluster of the customer's own, or a host that lets the admin run
MongoDB's user commands. **It doesn't work on MongoDB Atlas, on any tier.** Atlas's "Unsupported
Commands" table marks `createUser`, `updateUser`, `usersInfo`, `grantRolesToUser` and
`revokeRolesFromUser` unsupported on Free and Flex, M10+ Core and M10+ Infinite clusters alike
(`dropUser` on M10+ only), and Atlas rolls back a user change made other than through its UI, CLI or
Admin API. A URL whose host is an Atlas domain (`*.mongodb.net`, `*.mongodbgov.net`) is refused when
it's registered, pointing to "MongoDB Atlas" below, which goes through the Admin API instead. User
management runs on the primary, found with `hello` among the seed hosts only: a server naming a
primary outside them is refused, and a `mongodb+srv://` name's SRV targets must sit inside its own
domain (the spec's rule), so a server or a DNS answer can't send roll anywhere else. roll logs in with
SCRAM-SHA-256, checks the server's signature (a server that can't prove it knows the admin's
password isn't the one the URL names), and refuses an iteration count past 1,000,000. Rotation is
`updateUser` with a new `pwd` over TLS (MongoDB keeps only SCRAM credentials and redacts them from
its logs); `group` is a role, `name` in `authSource` or `name@db` (`read@shop`); a dynamic login is
`createUser` with it, and ending the lease kills its sessions where the admin may
(`killAllSessionsByPattern`) and drops it. MongoDB has no expiry for a user. Replies are read by a
small BSON reader that checks every length against the bytes present, caps nesting, and reads at
most 1 MiB. The server is the tenant's, so its replies are read by a small parser that bounds
nesting, counts and lengths by the bytes present.

**ClickHouse** too, over its HTTPS interface (`clickhouse://admin:…@host:8443/db`, ClickHouse
Cloud's port; no settings): rolld pins the address it checked, verifies the certificate against
the URL's host (the system's roots and `ca`), follows no redirect and uses no proxy, and reads at
most 64 KiB of an answer. Values go as query parameters (`{n:String}`), never into SQL. Passwords
go as `IDENTIFIED WITH sha256_hash`, so the server never sees one (its query log holds the hash):
rotation is `ALTER USER` on two users that take turns; a dynamic login is `CREATE USER`, `GRANT
<group>` and `DEFAULT ROLE <group>` (the group is a role); ending it drops the user, then stops
what it's still running (`KILL QUERY`). ClickHouse has no expiry for a user, so a dynamic login lasts until
roll ends its lease. Users made over SQL need the admin's `access_management`; on a self-managed
cluster, keep users in replicated access storage. Checked against ClickHouse 25.8: rotation (the old
password refused, the new one taken), a dynamic login that signs in with the role and can't once
dropped, an untrusted certificate and a wrong admin password refused, and no password in the
server's query log.

**RabbitMQ** too, as Vault's and Infisical's RabbitMQ engines, through its management HTTPS API
(`rabbitmq://admin:…@host:15671/vhost`; no vhost is `/`; no settings), with the same guards as
ClickHouse (the checked address pinned, the certificate verified, no redirects or proxy, answers
read up to 256 KiB). The admin needs the `administrator` tag (checked at registration, with the
vhost and the users). Passwords go as RabbitMQ's own salted SHA-256 (`password_hash`), so the
broker never sees one. Rotation sets a new password on two users that take turns, keeping their
tags; `group` names a template user whose permissions and topic permissions on the vhost a
dynamic user copies (no tags), all of them or none: an exchange without a topic permission is open
to every routing key, so a template with more than 100 is refused rather than copied in part, and
a grant that fails undoes the user. RabbitMQ has no expiry for a user: ending a lease deletes it, then
closes its connections where the broker has that route (3.11 and later). Checked against RabbitMQ
4: rotation (tags kept, the old password refused), a dynamic user with the template's permissions
that's gone once dropped, and an untrusted certificate, a wrong password and a user without the
administrator tag refused.

**SQL Server** (and Azure SQL Managed Instance) too, as Vault's MSSQL engine (`sqlserver://…`; the
URL may set `encrypt=true` and nothing else). Everything is encrypted and the certificate verified
against the URL's host (TDS 7.4 with `Encrypt=Required`; nothing in plain text, even where private
addresses are allowed; TDS 8 `strict` isn't offered: SQL Server 2022 on Linux refused it in testing),
and a redirect to another server (Azure's gateway) is refused, since roll connects only to the
address it checked. Rotation is `ALTER LOGIN [name] WITH PASSWORD` on two SQL logins that take
turns; a dynamic login is `CREATE LOGIN`, then `CREATE USER … FOR LOGIN` and `ALTER ROLE <group> ADD
MEMBER` in the URL's database (the group is a database role). It has no `VALID UNTIL` either:
ending a lease disables the login first (that works while it's connected, so nothing can log in
with it even if a lingering session makes the drop fail and the sweeper retries), kills its
sessions, then drops the user and the login. Registering checks the admin login's server
permissions: `ALTER ANY LOGIN`, and for dynamic logins `VIEW SERVER STATE` and `ALTER ANY
CONNECTION`. roll's passwords mix upper- and lowercase letters and digits, which SQL Server's
password policy requires (a lowercase-and-digits one is refused, as checked live). A conversation reads at most 4 MiB from the server, on top of the
driver's own bounds. Checked against SQL Server 2022 in Docker with a certificate from a private CA:
rotation (the rotated login signs in), a dynamic login that signs in with the group's rights and
can't once dropped, and an untrusted certificate refused. With TLS 1.3 enabled on the server as
well (`tlsprotocols = 1.2,1.3`), SQL Server 2022 on Linux refused TDS 7.4 logins, Microsoft's own
`sqlcmd` included: such a server needs TLS 1.2 allowed.

**Elasticsearch and OpenSearch** too, as Vault's Elasticsearch plugin, through their security REST
APIs over HTTPS (`elasticsearch://admin:…@host:9200` or `opensearch://admin:…@host:9200`; Elastic
Cloud's `…es.io:443` works too; no path or settings), with the same guards as ClickHouse (the
checked address pinned, the certificate verified against the URL's host, no redirects or proxy,
answers read up to 64 KiB). Elasticsearch's users are the native realm's: rotation is `POST
_security/user/<name>/_password`, a dynamic user `PUT _security/user/<name>` with `roles:
[<group>]`, and ending the lease deletes it. OpenSearch's are the security plugin's internal
users: rotation is a JSON patch of the password alone (`PATCH
_plugins/_security/api/internalusers/<name>`), so the user's roles, backend roles and attributes
stay, and a dynamic user gets the group in `opendistro_security_roles`. `group` is a role. Both
clear a user's cached credentials when it changes, so the old password is refused at once and a
deleted user's next request fails; neither has an expiry for a user, so a dynamic one lasts until
roll ends its lease. The password goes in the request body over TLS; a refusal of a request with a
body is reported by its status and `error.type` alone, since Elasticsearch quotes request bodies
in some errors. The admin needs, on Elasticsearch, the `manage_security` cluster privilege (a role
with only that is enough; there's no narrower one for users), and on OpenSearch a user mapped to a
role in `plugins.security.restapi.roles_enabled` (`security_rest_api_access` on a default
install, or the domain's master user on Amazon OpenSearch Service). OpenSearch's reserved and
hidden users (its `admin`) can't be changed through the API, so they can't take turns. For example:

```sh
# Elasticsearch: a role for roll, two users that take turns, a role dynamic users get.
PUT _security/role/roll_admin   {"cluster": ["manage_security"]}
PUT _security/user/roll_admin   {"password": "…", "roles": ["roll_admin"]}
PUT _security/role/reader       {"indices": [{"names": ["app"], "privileges": ["read"]}]}
echo 'elasticsearch://roll_admin:…@es.example.com:9200' |
  roll secrets databases add search --role app_blue --role app_green --group reader
```

**Cassandra and ScyllaDB** too, as Vault's Cassandra engine, over CQL's native protocol v4 with
TLS (`cassandra://admin:…@host:9142/keyspace`; the keyspace is optional and checked at
registration; no settings). rolld speaks the protocol itself through nosql-proto's bounded frames
(capped at 256 KiB), on one connection to the address it checked, with the certificate verified
against the URL's host: no driver goes looking for the cluster's other nodes. Rotation is `ALTER
ROLE "<name>" WITH HASHED PASSWORD = '…'` on two roles that take turns, then up to 5 s until the
role logs in with the new password before it's handed out (Cassandra's credentials cache, warm from
an app's logins, refuses it for up to `credentials_validity`, 2 s by default; ScyllaDB takes it at
once), kept with a warning naming the role if it never does; a dynamic login is `CREATE
ROLE "<name>" WITH LOGIN = true AND HASHED PASSWORD = '…'` and `GRANT "<group>" TO "<name>"` (the
group is a role), dropped if the grant fails. Neither database takes a password as a bound value,
and both keep a traced statement whole (`system_traces.sessions`, for a client that asks or under
`nodetool settraceprobability`), so the statement holds rolld's bcrypt of the password, never the
password: `$2a$` at cost 10, Cassandra's default and the only prefix it takes (`$2b$` and `$2y$` are
"Invalid hashed password value. Please use jBcrypt."; ScyllaDB takes all three, at any cost).
Cassandra 5.0.9 takes the hashed form in both statements, from the narrower admin below too.
ScyllaDB 2026.3.3 takes it only from a superuser ("Only superusers can create a role with a hashed
password.") and only in `CREATE ROLE`: it answers `ALTER ROLE … WITH HASHED PASSWORD` with a server
error (`std::get: wrong index for variant`, nothing changed) even then. So a refusal, a server error
or a syntax error (a server without `HASHED PASSWORD`) sends the statement again with `PASSWORD =
'…'`, over TLS: on ScyllaDB rotations and a lease's end always go plain, and dynamic logins do
unless the admin is a superuser. Its audit log (`audit: "table"` with DCL, on by default) masks that as
`PASSWORD = '***'`, as Cassandra's audit and full-query logs do; its traces don't. roll's passwords
are letters and digits, so nothing needs escaping, and names are quoted (their case holds). A
refused statement holding a password reports a syntax error by its kind alone (the server quotes
the statement in one) and any other with the password, or its hash, cut out.
Neither has an expiry for a role: ending the lease gives the role a password nobody knows, then
`DROP ROLE IF EXISTS`. Cassandra caches each role's credentials on each node for up to
`credentials_validity` (2 s by default), so a login with an ended lease's password can still work
for that long, however the lease ends; set `credentials_validity` lower on the servers to shorten
it (ScyllaDB took a new password at once in roll's live checks). Registering checks that
both roles exist and can log in (`LIST ROLES OF`) and that the group exists; a server that lets
anyone in (`AllowAllAuthenticator`) is refused. The admin needs a superuser, or `CREATE`, `ALTER`,
`DROP`, `AUTHORIZE` and `DESCRIBE` on `ALL ROLES` and `SELECT` on `system_schema` for the keyspace check; the server needs `PasswordAuthenticator`,
and `CassandraAuthorizer` for the group's grants to mean anything. Differences seen: Cassandra 5.0
refuses a second password change on one role within 5 s (`Password for role … can only be changed
every 5000ms`; roll's turns are at least minutes apart, and a lease's end tries the unknown
password, then drops anyway); ScyllaDB 2026.3 makes no default `cassandra` superuser with a known
password (name one with `auth_superuser_name` and `auth_superuser_salted_password`) and its `LIST
ROLES` has no `datacenters` column. For example:

```sql
CREATE ROLE roll_admin WITH LOGIN = true AND PASSWORD = '…';
GRANT CREATE ON ALL ROLES TO roll_admin;  GRANT ALTER ON ALL ROLES TO roll_admin;
GRANT DROP ON ALL ROLES TO roll_admin;    GRANT AUTHORIZE ON ALL ROLES TO roll_admin;
GRANT DESCRIBE ON ALL ROLES TO roll_admin; GRANT SELECT ON KEYSPACE system_schema TO roll_admin;
CREATE ROLE reader;  GRANT SELECT ON KEYSPACE app TO reader;
-- echo 'cassandra://roll_admin:…@db.example.com:9142/dashboard' |
--   roll secrets databases add cql --role app_blue --role app_green --group reader
```

`scripts/secrets-outside-check.sh [es] [os] [cassandra] [scylla]` checks all four live in Docker
(Elasticsearch 9.5.5, OpenSearch 3.9.0, Cassandra 5.0.9 and ScyllaDB 2026.3.3, each with
authentication on and TLS from a CA it makes): registering as the narrower admin above, refusals
for a missing user, role or keyspace, a wrong admin password (never echoed) and an untrusted
certificate; rotation (the new password logs in, the old one is refused, the user keeps its roles);
a dynamic login that reads with the group's grants and can't write or read elsewhere; and its
deletion (refused at once, twice is fine). For CQL it traces every request and checks what the
servers kept: no password roll sent in Cassandra's traces, none of a login the superuser made in
ScyllaDB's, and ScyllaDB's audit log masking the rest.

### Directories (LDAP and Active Directory)

An OpenLDAP or Active Directory server roll doesn't run has its accounts' passwords rotated by roll
itself, as Infisical's LDAP rotation does, and makes a user per lease, as Vault's LDAP secrets
engine does. A project registers it (`POST …/directories`, `admin`; `roll secrets directories add
NAME --url URL --bind-dn DN [--flavor active_directory] [--account DN…] [--user-base-dn DN]
[--group DN…] [--ca FILE]`, the bind password on stdin; or the dashboard, next to databases outside roll):

- `url` is `ldaps://host[:636]`, or `ldap://host[:389]`, which always starts with StartTLS: nothing
  is ever sent in plain text, even where private addresses are allowed. Nothing follows the host
  (no base DN, scope or filter).
- `bind_dn` and `bind_password` are the account roll binds as. The password is sealed with the
  project's data key, bound to the directory's row (only the DN is shown), and never returned,
  logged or audited. The bind account can't be one of the managed accounts (rotating it would lock
  roll out).
- `flavor` is `openldap` (the default) or `active_directory`.
- `managed_accounts` are one or two accounts' DNs (managed links); `user_base_dn` is where dynamic
  users are made and `groups` the groups they join (dynamic links). One or both.
- `ca` is the server's CA certificates (PEM), trusted as well as the system's: most domain
  controllers have a certificate from the domain's own CA. The certificate must name the URL's
  host in its subjectAltName (a name only in the subject's CN is refused): a Windows domain
  controller's from AD CS does, but the one Samba makes for itself doesn't, so give Samba one
  (`tls certfile`, `tls keyfile`).

Registering binds once, outside any transaction, and finds every account, group and the base (a
base search for each): a refusal is a 400 with the server's reason, never the password. One project
can't register the same account on one host twice (the two would undo each other's passwords).

The bind password is replaced in place (`PATCH …/directories/{id} {bind_password}`, `admin`;
`roll secrets directories replace ID`, the password on stdin): change it in the directory first,
then here. roll binds with it and finds the accounts, groups and base again before keeping it.
The registration is then the replacer's (its `created_by`, so its links act at their rights from then on; the audit row names both, and a workload identity's login can't replace it), as for a SaaS rotator's credential; a refused one is a 400 that changes nothing, and links keep working through it.

It's the link kind `directory`, with fields `username` (the account's DN) and `password`, one
credential (`login`), `managed` or `dynamic`; the dashboard suggests `LDAP_BIND_DN` and
`LDAP_PASSWORD`. An Active Directory login also has `upn` (`LDAP_UPN`: its `userPrincipalName`,
else the implicit `sAMAccountName@domain` every account has, the domain being its DN's `DC=`
parts) and `account_name` (`LDAP_USERNAME`: its `sAMAccountName`), for applications that log in
with those rather than a DN; a managed account's are read before its password changes. Linking
them to an OpenLDAP directory is refused.

**Managed.** With two accounts, they take turns exactly as a database's two roles do (above): each
issue (linking, every `rotate_days`, `…/rotate`) sets a new password on the account not handed out
last and hands it out, so the one in use keeps working until its grace period ends; then its
password is replaced by one nobody knows. Rotating again within the grace period is a 409. **With one
account there is no grace:** each rotation replaces its password at once, so whatever still holds
the old one fails from that moment, and a second rotation within two minutes of the first is a 409
(the first is still being stored). Either way a directory's managed credential serves one
environment (409 elsewhere).

**Dynamic.** Each lease gets `cn=roll-<lease>,<user_base_dn>` with a random password, its
`description` naming the lease (`roll secrets lease lse_… (roll secrets staging LDAP_PASSWORD for
job:sync)`), and membership of every group (`member`). Ending the lease (expiry, `DELETE
…/leases/{id}`) deletes it; a user that's gone already counts as deleted. If making it fails midway
(a group refused it), what was made is deleted before the resolve answers. On Active Directory the
user is made disabled, given its password, then enabled; its `sAMAccountName` is `roll-` and 15
characters of the lease id, its `userPrincipalName` that name at `user_base_dn`'s domain, and its
`accountExpires` the lease's end plus five minutes, moved by each renewal, so the domain refuses it
after the lease even if roll is down. OpenLDAP has no expiry
for an entry: a user lasts until roll ends its lease. Checks, sandboxes and previews (untrusted)
never get a dynamic user. Dynamic links work in any number of environments.

**Passwords** are 32 characters with upper- and lowercase letters and digits; Active Directory's
also hold a symbol from `!#%+-.:=?@^_~`, for its complexity policy. On OpenLDAP a password is set
with the Password Modify extended operation (RFC 3062) where the root DSE lists it, so slapd hashes
it as configured (`olcPasswordHash`), else by replacing `userPassword`. On Active Directory it's a
replace of `unicodePwd` with the password in double quotes as UTF-16LE, which the domain accepts
only over TLS. A domain keeps taking an account's previous password for a while after a reset
(NTLM's old password allowed period, an hour by default; Samba accepts it for simple binds too), so
roll sets a throwaway password first and then the new one: the password it replaces stops working
at once, as above.

rolld connects the way it reaches a database outside roll: it resolves the host itself, refuses a
private address (`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE` allows them for local development), connects to
the address it checked, and verifies the certificate against the URL's host. A conversation has 15
seconds, connecting included, and reads at most 1 MiB from the server; searches are base searches
for one entry.

The bind account needs, at least:

| Flavor | Managed accounts | Dynamic users |
| --- | --- | --- |
| `openldap` | `write` on each account's `userPassword` (`olcAccess: to dn.exact="cn=app-blue,…" attrs=userPassword by dn.exact="cn=roll,…" write`), and `read` on the root DSE's `supportedExtension` | `write` on `entry` and `children` of `user_base_dn` (to add and delete users) and on the new users' attributes, and `write` on each group's `member` |
| `active_directory` | the *Reset Password* extended right on each account (Delegate Control, "Reset user passwords and force password change at next logon") | *Create* and *Delete User objects* on the `user_base_dn` OU, *Reset Password* and write `userAccountControl` and `accountExpires` on its users (inherited, for `User` objects), and write `member` on each group. The attributes a user is made with (`description`, `sAMAccountName`, `userPrincipalName`) need nothing more: creating it covers them |

Checked against OpenLDAP 2.4 (`osixia/openldap:1.5.0`, a certificate from a private CA) over
LDAPS and StartTLS, bound as an account with only the `openldap` row's rights (`olcAccess` above):
the bind proof and a missing account refused, a new password that binds while the old one is
refused (stored `{SSHA}` through Password Modify), a dynamic user that binds and is in its group,
then deleted and out of the group, a second delete that's fine, and an untrusted certificate
refused (`a_real_openldap_sets_passwords_and_makes_and_deletes_users` in
`crates/rolld/src/secrets/directory.rs`, ignored: run by hand with `ROLL_E2E_LDAP_*`).

Checked against Samba's AD DC 4.22 (Debian trixie's `samba-ad-dc`, a domain provisioned with
`samba-tool domain provision`, its default policies) over LDAPS with a certificate from a private
CA, bound as an account given only the `active_directory` row's rights (`samba-tool dsacl set`,
the ACEs `CR` Reset Password on the account; `CCDC` for `User` on the OU plus inherited `CR` Reset
Password and `WP` on `userAccountControl` and `accountExpires`; `WP` on the group's `member`): the
bind proof, a missing account and a wrong bind password refused, a certificate from a CA that isn't
trusted refused (and Samba's own certificate, which has no subjectAltName); a managed account's new
password binds and its old one is refused at once, under Samba's default hour of old passwords; its
`sAMAccountName` and implicit UPN read, and the UPN binds; a dynamic user made disabled then
enabled (`userAccountControl` 512), with its `sAMAccountName`, UPN (which binds) and
`accountExpires`, in its group, its expiry moved by a renewal; one whose `accountExpires` has passed
refused; deleting it, and deleting it again
(`a_real_active_directory_sets_passwords_and_makes_expires_and_deletes_users`, ignored: run by hand
with `ROLL_E2E_AD_*`). Samba isn't Windows Server: not yet run against one are Windows' password
policy and fine-grained password policies with roll's passwords, its old-password period after a
reset, an AD CS certificate, LDAP signing and channel binding requirements, and replication
between domain controllers (a user made on one and bound on another right after).

A directory a key links to, or with a retired password or a dynamic user still to delete, can't be
deleted (409).
### Gateways (private networks)

A database or directory that only has a private address (inside a VPC, behind a firewall) is reached
through a **gateway**, as Infisical's and Akeyless' gateways reach them: a small process the team
runs inside the network. It dials out to roll over one WebSocket, and roll's conversations with
private hosts travel through it. Nothing listens inside the network, and the gateway decides what
it may reach, not roll.

**Records.** A gateway is a project resource (`gw_…`): `POST /v1/secrets/projects/{id}/gateways`
(`admin`; `roll secrets gateways add NAME`, or the dashboard's Gateways panel) makes the record and,
unless `"token": false`, its credential: a roll token (`rlt_…`, roll-access's) with one rule,
`{"product": "secrets", "resources": [{"id": "gw_…"}], "actions": ["write"]}`, shown once. That
rule reaches exactly one route, the gateway's own link; nothing else in roll names a gateway by id.
It's made through roll-access (`Access::create_grant`, as `POST /v1/access/tokens`), so it's
listed, revoked and audited with every other token, and roll-access looks it up on every connect.
roll makes it for people and the operator only, never for a token (a project-wide rule doesn't
cover a gateway's id), like identities. A project admin's is theirs (made from their session, with
its recent sign-in) and acts within their session: rolld's gate places a gateway in its project
(`Secrets::gateway_project`), so it opens the link while they may write there. A link opens only for a grant with a rule that names the
gateway by id with `write`: a rule on every resource (`"resources": "*"`, an operator's scoped
token, an admin's agent with every right) is refused with a 403, so no broad grant takes a
project's private network over. A gateway on Kubernetes, EC2 or in CI can instead log in
with its own OIDC token: a workload identity made with `"gateway": "gw_…"` mints exactly that rule
at each login (its environments, folders and actions are refused, they don't apply), for its
`ttl_minutes`; the gateway logs in again at four fifths of its token's life (at least a minute
before the end, timed on roll's clock from the login's `Date`) and opens a new link, which replaces
the old one: streams in flight finish on the old link, and any asked of it after the switch open on
the new one. Deleting or re-keying the identity drops the link at once. In the dashboard, the
identity form's "A login gets" picks the gateway. `GET
…/gateways` lists them with their status, `DELETE …/gateways/{id}` (`admin`; `roll secrets
gateways rm`) deletes one no database or directory uses (409 otherwise), revokes the token made
with it and closes its link at once.

**The binary.** `roll --url https://roll.example.com secrets gateways up --gateway gw_… --allow
10.0.0.0/8:5432 --allow ldap.corp.internal:636` (or `--allow-file FILE`, one entry a line, `#`
comments), with the token in `ROLL_GATEWAY_TOKEN` (or `--token-file`), or `--identity idn_…` and
the OIDC token in a file (`--oidc-token-file`, re-read at each login: Kubernetes' projected token,
`/var/run/secrets/…`; make the identity with `roll secrets identities add NAME --issuer … --subject
… --gateway gw_…`). It's a subcommand of `roll` (`crates/roll-cli`) beside the gateway's `ls`,
`add` and `rm` (`roll gateway` is roll code's model gateway already), over a small crate,
`crates/roll-gateway`, that holds the wire, the multiplexer, the allow-list and the agent loop:
rolld and the CLI share the wire, and the crate is tested on its own (no product in it). One
binary that's already on the machine is the simplest thing to run in a container (`roll secrets
gateways up` is its whole entrypoint), and it needs no project: its credential names the gateway. It opens one WebSocket to `GET
/v1/secrets/gateways/{id}/connect` and reconnects with jittered exponential backoff (0.5 s
doubling to 30 s, ±50%); a 4401 close (credential refused or gateway deleted) stops it, unless it
logs in through an identity, which logs in again first.

**The allow-list is the gateway's.** Each `--allow` is `HOST:PORT`, `*.SUFFIX:PORT` or `CIDR:PORT`
(IPv6 in brackets), where `PORT` is one port, a range `LOW-HIGH` (both included, 1–65535, `LOW <=
HIGH`: `10.0.0.0/8:5432-5439`) or `*`. An entry that doesn't parse stops the gateway at start, saying
which. The gateway refuses anything else before resolving
or dialing: a name must match a name entry, or resolve (on the gateway, with the network's DNS) only
to addresses inside a CIDR entry for that port; an IP literal must be inside a CIDR entry. Without
an entry it refuses everything. So a compromised or buggy roll can't use it to scan or reach the
rest of the network: it reaches what the team listed and nothing more. The gateway reports its list
in its hello (shown in the Gateways panel), but roll never widens or edits it. An SRV lookup
(`mongodb+srv://`) follows the same list: the gateway looks a record up only when the list could
allow a target of it (a CIDR entry, or a name or suffix entry under the record's parent domain), and
answers only when every target passes the check above; otherwise it refuses without naming the
target to roll, and logs the target itself.

**roll's own check stays.** A database or directory registered with `"gateway": "gw_…"` (a gateway
of the same project) may name a private address or a name only the network resolves: rolld doesn't
resolve it, and asks the gateway to open `host:port`. Every other path keeps the public-only rule
(`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE` for local development only). TLS settings don't change with a
gateway: TLS still runs end to end from rolld to the server and is verified against the URL's host,
so the gateway relays ciphertext and never sees a password or a query.

**Wire.** Binary WebSocket messages, each `[type u8][stream u32 BE][payload]`, at most 64 KiB (both
sides set it as the WebSocket's message limit). The gateway's first message is `hello` (JSON:
version, its allow-list, its limits) and roll answers `welcome` (the node). Then roll sends `open`
(JSON `{host, port}`, 1 KiB at most) with a new stream id; the gateway answers `opened` or
`refused` (a reason: "not in the allow-list", "connection refused"), and both sides send `data`
(up to 16 KiB), `window` (credit), `fin` (end of that direction) and `reset`. roll may also send
`resolve` (JSON `{srv}`, an SRV name such as `_mongodb._tcp.cluster0.corp.internal`) with a new
stream id that never becomes a stream; the gateway looks it up with the network's DNS and answers
`resolved` (JSON `{targets}`, `host:port` each, 16 at most: more ends the link, and roll reads only
DNS names and ports from it) or `refused`. Lookups waiting count against a link's 32 streams. Pings
both ways every 20 s; 60 s of silence ends the link.

**Bounds.** Every stream has a 256 KiB window each way: a side sends only as many bytes as the other
granted, and grants more only as its reader takes them, so a slow reader holds at most a window,
and a peer that sends past it ends the link. Buffers grow with the bytes actually received, never
from a length the peer sent. A link carries at most 32 streams at once (the gateway refuses more),
each stream lives at most 20 s (a conversation's 15 s, connecting included, plus a margin) on both
sides, and `open` waits 10 s for an answer. Only the newest link of a gateway opens streams: a new
connect replaces the older one, which finishes its streams (20 s at most) and closes with 4409.

**Audit, both sides.** roll writes `gateway.connect` and `gateway.disconnect` rows (node, version,
the token's id) and a `gateway.stream` row per stream (the target `host:port`, and how it ended: bytes each way, or
the gateway's refusal).
The gateway logs one line per stream (`stream 7 open db.internal:5432 -> 10.0.3.4:5432`, `stream 7
closed: 1.2 KiB up, 3.4 KiB down` or `stream 8 refused 10.9.9.9:22: not in the allow-list`). Never
the bytes, a password or the token.

**Fleet.** Like an owner's agents (docs/code/cluster.md, "An owner's agents"), a gateway's link
lives on the holder of the lease `secrets:gateway:<id>`, from rolld's roll-cluster handle: the
connect is dispatched there (`Cluster::dispatch` forwards the upgrade), the link holds the lease's
guard, and when the lease moves the old holder closes the link with 1012 and the gateway reconnects
to the new one. A conversation that needs gateway X runs on X's holder: rolld dispatches the whole
provider call (`check`, `set_password`, `create_login`, `extend_login`, `drop_login`, and a
directory's) to the internal route `POST /internal/secrets/gateways/{id}/call`, its body sealed with
the deployment key every node shares (the admin URL and the new password are in it), so bytes never
stream between nodes and roll-cluster's 4 MiB forward limit holds. On one node all of this is a
no-op: the link and the call are local.
The internal route takes only a request another node signed (`roll_cluster::Forwarded`).
`secrets::gateway`'s `a_gateways_link_follows_its_lease_across_two_nodes` runs two nodes in one
process on one store and one in-memory roll-cluster backend, behind a load balancer: the link lands on
the lease's holder, a call made on the other node is dispatched there and rotates a password on an
HTTPS ClickHouse through the gateway, an unsigned or forged request to the internal route is
refused (403, 401), and when the holder drains the link closes with 1012 and the gateway comes back
on the other node, where calls work again.
`elasticsearch_and_cassandra_are_reached_through_the_gateway_and_only_on_its_allow_list` runs a
real gateway against an Elasticsearch-shaped HTTPS fake and a CQL fake over TLS: registering and
rotating through the gateway, the hashed CQL statements (never the password), TLS checked in rolld
with the database's CA, and a server the allow-list doesn't name refused by the gateway, never
dialed.

**Status.** Each link writes its status to the gateway's row (shared by every node): `connected`,
the `node`, `version`, the allow-list it reported, `connected_at`, `last_seen_at` (every 30 s while
up). It's online when connected and seen within 90 s.

**Revocation takes effect at once.** Before every stream it opens (each provider call through the
gateway asks for one), the link looks up its token through roll-access, as the connect does, and
the gateway's record, never cached. If either is gone (the token revoked or expired, its maker no
longer reaching the project, the gateway deleted), the stream is refused and the link closes with
4401. `DELETE …/gateways/{id}`, deleting or re-keying the identity that logged a gateway in, and a
person losing admin of the project (demoted, removed: `member_changed` re-checks every gateway of
the project, so a link they opened or a gateway they made closes then, not 30 s later), also
re-check the link on the lease's holder right away, through the same dispatch as the calls
(`Call::Recheck`), so a link with no stream open closes too. A holder that can't be reached doesn't
fail the delete: the next stream's check covers it. An idle link still re-checks every 30 s, as a
backstop.

**Where it plugs in.** Databases outside roll (`gateway` on `POST …/outside-databases`: every
engine, Postgres, MySQL, SQL Server, ClickHouse, RabbitMQ, Redis, MongoDB, Elasticsearch,
OpenSearch, Cassandra and ScyllaDB, `mongodb+srv://` included) and directories (`gateway` on `POST
…/directories`). Postgres, SQL Server, Redis, MongoDB, Cassandra and ScyllaDB take the gateway's
stream directly (CQL's TLS runs in rolld over it, its frame and row caps as without a gateway).
ClickHouse, RabbitMQ, Elasticsearch and OpenSearch speak HTTPS through one small
client (hyper's, `outside/https.rs`) whose only connector is the conversation's way to the server:
a gateway's stream, or the address rolld resolved and checked, with TLS run in rolld against the
URL's host (SNI and verification, the engine's `ca`), no redirects, no proxy, answers read up to a
bound. For `mongodb+srv://` the gateway looks the SRV record up (a private cluster's name usually
resolves only inside the network); rolld still keeps only targets inside the record's parent
domain, then opens a stream to each host it needs. MySQL and LDAP clients take a socket, so rolld
hands them a loopback socket whose other end it relays to the stream, accepting only the connection
its own process made (directories pin their checked address the same way). `roll secrets
outside-databases add … --gateway gw_…`, `roll secrets directories add … --gateway gw_…`, and the
dashboard's forms offer the project's gateways.



### Snowflake

A Snowflake account has a service user's key rotated by roll, with no downtime, and makes a user
per lease, as Vault's Snowflake database plugin does. A project registers the account (`POST
…/snowflake-accounts`, `admin`; `roll secrets snowflake add NAME --account A [--privatelink]
--admin-user U [--admin-role R] --key FILE|- [--auth password] [--user U] [--role R…]`; or the
dashboard, next to directories):

- `account` is the account identifier: `myorg-myaccount`, or a locator such as
  `xy12345.us-east-2.aws`. Only letters, digits, `-`, `_` and `.` are accepted, with no
  `.snowflakecomputing.com`. Statements go to `https://<account>.snowflakecomputing.com`, or to
  `<account>.privatelink.snowflakecomputing.com` with `privatelink: true`. No other host is ever
  contacted.
- `admin_user` is the user roll signs in as, with key-pair JWT auth. `admin_private_key` is its RSA
  private key: PEM, PKCS#8 unencrypted or PKCS#1, 2048 to 4096 bits. The key is sealed with the
  project's data key, bound to the account's row, and never returned, logged or audited. Only its
  public fingerprint is shown (`admin_key_fp`, as `DESC USER` shows `RSA_PUBLIC_KEY_FP`).
  `admin_role` is the role statements run as (default: the admin user's default role).
  The key is replaced in place (`PATCH …/snowflake-accounts/{id} {admin_private_key}`, `admin`;
  `roll secrets snowflake replace ID --key FILE|-`), with no downtime: set the new public key as
  the admin user's `RSA_PUBLIC_KEY_2`, replace it here (roll signs in with it and finds the managed
  user and the roles first), then unset the old one. The registration is then the replacer's (its `created_by`, so its links act at their rights from then on; the audit row names both, and a workload identity's login can't replace it), as for a SaaS rotator's credential; a refused one is a 400 that changes nothing, and links keep working through it.
- `auth` is how the credentials roll hands out sign in: `key_pair` (the default) or `password`, for
  users that can't use keys.
- `managed_user` is the user managed links rotate. It can't be the admin user, because rotating it
  would lock roll out.
- `roles` are the roles dynamic users may be granted, at most 16. `ACCOUNTADMIN`, `ORGADMIN`,
  `GLOBALORGADMIN` and `SECURITYADMIN` are refused.
- At least one of `managed_user` and `roles` must be set.

User and role names are names Snowflake reads unquoted: letters, digits, `_` and `$`, not starting
with a digit. roll upper-cases them and always quotes them in statements, so a role created with a
quoted lower-case name can't be used. No other text a tenant sends goes into a statement. A
`COMMENT` keeps only letters, digits and `_-.:#/@` and spaces.

Registering signs in once, outside any transaction. It runs `DESCRIBE USER` on the managed user and
`SHOW ROLES LIKE` for each role. A refusal is a 400 with Snowflake's code and message, never the
key. One project can't register the same managed user on one host twice, because the two
registrations would undo each other's keys.

It's the link kind `snowflake`, with one credential (`login`) of three fields: `user`, `account`, and
`private_key` (PKCS#8 PEM) or `password`, whichever the account's `auth` gives. A link to the other
one is a 400 when it's written. The links are `managed` or `dynamic`. The dashboard suggests
`SNOWFLAKE_USER`, `SNOWFLAKE_ACCOUNT` and `SNOWFLAKE_PRIVATE_KEY` (or `SNOWFLAKE_PASSWORD`). The
`account` field is the identifier as registered, with `.privatelink` appended when it's reached
over PrivateLink. That's what Snowflake's connectors take.

**Managed, key pairs.** A Snowflake user has two key slots, `RSA_PUBLIC_KEY` and
`RSA_PUBLIC_KEY_2`, and they take turns as a database's two roles do (above). Each issue (linking,
every `rotate_days`, `…/rotate`) makes a new 2048-bit key pair and sets its public half in the slot
not handed out last (`ALTER USER … SET RSA_PUBLIC_KEY_2 = '…'`). It then hands out the private
half. The other slot's key keeps working until its grace period ends, and then the slot is cleared
(`ALTER USER … UNSET RSA_PUBLIC_KEY`). Rotating again within the grace period is a 409.

If only the first slot holds a key when the account is registered (a key set by hand), roll's first
key goes in the second slot. The hand-set key keeps working until the second rotation.

**Managed, passwords.** One user has no second slot, so there is no grace: each rotation replaces
the password at once (`ALTER USER … SET PASSWORD = '…' MUST_CHANGE_PASSWORD = FALSE`). A second
rotation within two minutes of the first is a 409. A `TYPE = SERVICE` user can't have a password,
so the managed user must be `LEGACY_SERVICE` or `PERSON`.

Either way, an account's managed credential serves one environment (409 elsewhere).

**Dynamic.** Each lease gets the user `ROLL_<LEASE>` (for example `ROLL_LSE_…`). It is created by
these statements:

```sql
CREATE USER "ROLL_LSE_…" TYPE = SERVICE RSA_PUBLIC_KEY = '…' DEFAULT_ROLE = "LOADER"
  DAYS_TO_EXPIRY = 1 COMMENT = 'roll secrets lease lse_… (…)';
GRANT ROLE "LOADER" TO USER "ROLL_LSE_…";
```

With `auth: password` the user is `TYPE = LEGACY_SERVICE` with a random password. The roles are the
link's `roles` option, a subset of the account's (default: all of them), and the first is its
`DEFAULT_ROLE`. A link that names another role is a 400 when it's written.

`DAYS_TO_EXPIRY` is the lease's end plus five minutes, rounded up to whole days. Each renewal moves
it (`ALTER USER … SET DAYS_TO_EXPIRY`), so Snowflake refuses the user within a day of its lease
even if roll is down.

Ending the lease (expiry, `DELETE …/leases/{id}`) runs `DROP USER IF EXISTS`. If making the user
fails midway (a grant refused), the user is dropped before the resolve answers. Checks, sandboxes
and previews (untrusted) never get a dynamic user. Dynamic links work in any number of
environments.

**Passwords** are 32 characters with upper- and lowercase letters, digits and a symbol from
`!#%+-.:=?@^_~`, which fits Snowflake's default password policy and needs no quoting. A statement
that holds a password is never in an error: a refusal then says only Snowflake's code and SQLSTATE,
never its message. Snowflake's own query history may keep that statement's text. Key pairs put
nothing secret in a statement, so prefer them.

rolld sends each statement to the SQL API (`POST /api/v2/statements`) with a key-pair JWT for the
admin user (`X-Snowflake-Authorization-Token-Type: KEYPAIR_JWT`; it lives ten minutes). The request
goes through the same guarded client as webhooks and syncs: https only, a public address it resolved
itself (`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE` allows private ones for local development), no redirects,
15 seconds per request, and at most 1 MiB read from an answer. A statement still running (202) is
polled once a second for up to 30 seconds. An account with a network policy must allow roll's
egress addresses for the admin user.

The admin role needs, at least:

```sql
CREATE ROLE ROLL_ADMIN;
GRANT ROLE ROLL_ADMIN TO ROLE SYSADMIN;  -- or wherever your role hierarchy keeps it
CREATE USER ROLL_ADMIN TYPE = SERVICE DEFAULT_ROLE = ROLL_ADMIN RSA_PUBLIC_KEY = '…';
GRANT ROLE ROLL_ADMIN TO USER ROLL_ADMIN;
-- Managed: DESCRIBE and ALTER the service user (its key slots or its password).
GRANT OWNERSHIP ON USER SVC_APP TO ROLE ROLL_ADMIN COPY CURRENT GRANTS;
-- Dynamic: make users (it owns them, so it can renew and drop them) and grant them its roles.
GRANT CREATE USER ON ACCOUNT TO ROLE ROLL_ADMIN;
GRANT OWNERSHIP ON ROLE LOADER TO ROLE ROLL_ADMIN COPY CURRENT GRANTS;
```

`GRANT ROLE` needs ownership of the role being granted. Owning the listed roles is the narrow way.
The alternative, `GRANT MANAGE GRANTS ON ACCOUNT`, lets the admin role grant any role, so avoid it.

The flow is tested against a fake SQL API that checks the JWT's signature and claims
(`a_snowflake_account_rotates_key_slots_in_turn_and_makes_a_user_per_lease`). The statements, the
JWT's `iss`/`sub` form, the SQL API's answers and the grants above follow Snowflake's documentation
and haven't been run against a real account yet.

An account a key links to, or with a retired key or a dynamic user still to drop, can't be deleted
(409).
### MongoDB Atlas

Atlas manages database users only through its UI, CLI and Admin API ("Databases outside roll"
explains why its clusters can't be reached the other way), so roll rotates an Atlas project's users
and makes a user per lease through the Admin API, as Vault's MongoDB Atlas database plugin does. A
project registers the Atlas project (`POST …/atlas-projects`, `admin`; `roll secrets atlas add NAME
--group-id ID --client-id ID [--user A --user B] [--role R…]`, the client secret on stdin; or the
dashboard, next to Snowflake):

- `group_id` is the Atlas project's id (24 hex digits; the Admin API calls it `groupId`).
- `client_id` and `client_secret` are an organization service account's (`mdb_sa_id_…`,
  `mdb_sa_sk_…`). The secret is sealed with the project's data key, bound to the registration's row,
  and never returned, logged or audited. Answers show only the client id. A new secret of the same
  service account replaces it in place (`PATCH …/atlas-projects/{id} {client_secret}`, `admin`;
  `roll secrets atlas replace ID`, the secret on stdin): roll takes a token with it and finds the
  managed users first; revoke the old secret at Atlas after. The registration is then the replacer's (its `created_by`, so its links act at their rights from then on; the audit row names both, and a workload identity's login can't replace it), as for a SaaS rotator's credential; a refused one is a 400 that changes nothing, and links keep working through it.
- `managed_users` are two database users (password users on `admin`) that managed links rotate in
  turn. Both must exist when the project is registered.
- `roles` are what dynamic users get, as the Atlas CLI writes them: `role@db` or
  `role@db.collection` (`readWrite@shop`, `read@shop.orders`), built-in or custom, 16 at most.
  `atlasAdmin` is refused. Atlas checks a custom role when it creates a user.
- At least one of `managed_users` and `roles` must be set. One project can't register a user
  another of its registrations already rotates in the same Atlas project (409).

Registering takes a token and reads the managed users (or, with none, lists the project's users)
once, outside any transaction. A refusal is a 400 with Atlas's status and error code, never its
message or the secret.

**Calls.** The service account's token comes from `POST https://cloud.mongodb.com/api/oauth/token`
(client credentials: `Authorization: Basic <client_id:client_secret>`,
`grant_type=client_credentials`). It is kept in rolld's memory per registration until a minute
before its `expires_in` (an hour), never stored or logged, and a 401 from the API takes one new
token and retries once. A wrong secret is Atlas's `invalid_client`. The calls are:

| Call | Version (`Accept`, and `Content-Type` with a body) |
| --- | --- |
| `GET /api/atlas/v2/groups/{groupId}/databaseUsers?itemsPerPage=1` (registering with no managed users) | `application/vnd.atlas.2023-01-01+json` |
| `GET …/databaseUsers/admin/{username}` | `application/vnd.atlas.2023-01-01+json` |
| `PATCH …/databaseUsers/admin/{username}` (a password, or a dynamic user's `deleteAfterDate`) | `application/vnd.atlas.2023-01-01+json` |
| `POST …/databaseUsers` (a dynamic user) | `application/vnd.atlas.2023-01-01+json` |
| `DELETE …/databaseUsers/admin/{username}` (a lease's end) | `application/vnd.atlas.2023-01-01+json` |
| `GET …/clusters/{name}`, else `GET …/flexClusters/{name}` (a link's cluster) | `application/vnd.atlas.2024-08-05+json`, `application/vnd.atlas.2024-11-13+json` |

`databaseUsers` has one resource version in the Admin API's specification (the 2025-03-12 release):
`2023-01-01`. Atlas answers 406 to a version a resource doesn't have, so no 2025 date is sent there.
A `PATCH` sends the user back as Atlas returned it, with only the password (or the date) changed,
as Vault's plugin does, so its roles and scopes stay as they are. Every call goes through the same
guarded client as Snowflake's: HTTPS to `cloud.mongodb.com` only (no other host is ever built into
a URL), a public address rolld resolved itself, no redirects, 15 seconds a request, and at most
256 KiB read from an answer. An error carries Atlas's status and `errorCode`, never a request body
or Atlas's message.

It's the link kind `mongodb_atlas`, with one credential (`login`) of three fields: `username`,
`password` (32 letters and digits: the API calls the field alphanumeric, and nothing needs escaping
in a connection string) and `connection_string`. The links are `managed` or `dynamic`. Two options:

- `cluster` names a cluster (dedicated or Flex). `connection_string` is then its public
  `mongodb+srv://…` string as Atlas gives it (`connectionStrings.standardSrv`; no credentials), and a
  dynamic user can reach only that cluster (`scopes`). A `connection_string` link without it is a
  400, and so is a cluster Atlas doesn't know (checked when the link is written).
- `roles` (dynamic only) picks some of the registration's roles (default: all of them).

The dashboard suggests `MONGODB_USERNAME` and `MONGODB_PASSWORD` (and `MONGODB_CONNECTION_STRING`).

**Managed.** The two users take turns as a database's two roles do ("Databases outside roll"): each
issue (linking, every `rotate_days`, `…/rotate`) sets a new password on the user not handed out
last and hands it out. The user in use keeps its password until its grace period ends; then its
password is replaced by one nobody knows. Rotating again within the grace is a 409, and an Atlas
project's managed credential serves one environment (409 elsewhere).

**Atlas applies a user change asynchronously.** Its API answers at once, and the cluster takes the
change when Atlas deploys it, about a minute in practice; Atlas's documentation gives no figure. So a
new password can be refused for a minute or so after a rotation, while the old login keeps working
through the grace. The grace is 60 minutes by default and a managed link can't set `grace_minutes`
below 5. Something that reads the new value right after a rotation should retry a refused login for
a minute or two.

**Dynamic.** Each lease gets the user `roll_<lease>` (`roll_lse_…`), made by `POST …/databaseUsers`
with its password, the link's roles, `deleteAfterDate` (the lease's end plus ten minutes), a
`description` and the label `roll-secrets-lease`. So Atlas deletes the user even if roll is down.
Atlas takes a date at most a week ahead, so for a lease of nearly a week the date is capped at a week
from the call, less five minutes: Atlas may then remove the user a few minutes before the lease
ends. A renewal moves the date (`PATCH`). Ending the lease (expiry, `DELETE …/leases/{id}`) deletes the
user; one Atlas already removed counts as deleted. If making the user fails, it's deleted again
before the resolve answers. Like a new password, a new user can take a minute to work. Checks,
sandboxes and previews (untrusted) never get a dynamic user. Dynamic users count against the Atlas
project's database user limit (100 by default, 900 at most).

**The service account's role.** Give it the organization role Organization Member and, on the one
project, **Project Database Access Admin** (`GROUP_DATABASE_ACCESS_ADMIN`). The Admin API's
specification requires that role for creating, updating and deleting database users, and Project
Read Only for reading users and clusters; every project role includes Project Read Only. No
narrower role manages database users (Project Stream Processing Owner can too, but it's deprecated
and grants much more). If the organization requires an API access list, add roll's egress
addresses to the service account's: Atlas checks a token's use, not its creation, against the list.

The flow is tested against a fake Admin API that checks the token, the versions and the bodies
(`an_atlas_project_rotates_two_users_in_turn_and_makes_a_user_per_lease`). The calls, the token
flow, the versions and the role follow Atlas's documentation and OpenAPI specification and haven't
been run against a real Atlas account yet.

A project a key links to, or with a retired password or a dynamic user still to delete, can't be
deleted (409).



### GitHub App tokens
A short-lived GitHub token per lease, from the project's own GitHub App, as Akeyless and Vault's
GitHub plugin give: a release job gets `GITHUB_TOKEN` that reads one repository and opens pull
requests in it, and nothing else, for as long as the job runs. Nobody keeps a personal access token
in a secret.

A project admin registers the App's installation (`POST …/github-apps {name, app_id,
installation_id, private_key, repositories, permissions, api_base?}`, `roll secrets github-apps
add deploy --app-id 123 --installation 456 --repo web --permission contents:write < key.pem`, or
the Credentials tab): the App's private key, as GitHub gave it, is sealed with the project's key and
bound to its row, and never shown again. `repositories` and `permissions` are the most any token
may reach, as Vault and Akeyless put the ceiling on the role: a link narrows within them, never
past them, so an environment's admin can't mint a token the project's admin didn't allow, and no
token ever reaches every repository with all the App's power. roll gets one token with the
ceiling first, and revokes it at once, so a wrong id, key or a ceiling wider than the installation
is refused with GitHub's own reason. `api_base` names a GitHub
Enterprise Server's API (`https://github.example.com/api/v3`); rolld reaches it as it does every
URL a tenant chose (public addresses only, no redirects, at most 64 KiB read).

The private key is replaced in place (`PATCH …/github-apps/{id} {private_key}`, `admin`; `roll
secrets github-apps replace ID < new-key.pem`): generate a second key in the App's settings,
replace it here (roll gets a token for the ceiling with it and revokes it at once), then delete the
old one at GitHub. Tokens already out keep working until they end. The registration is then the replacer's (its `created_by`, so its links act at their rights from then on; the audit row names both, and a workload identity's login can't replace it), as for a SaaS rotator's credential; a refused one is a 400 that changes nothing, and links keep working through it.

A key links to it `dynamic`, with field `token`. `options.repositories` names some of the App's
repositories (`["web"]`; none: all of the App's), and `options.permissions` maps permission names
to `read`, `write` or `admin` within the App's (`{"contents": "read"}`; none: the App's). Code
nobody vetted (checks, sandboxes, untrusted previews) never gets a token: an untrusted resolve
issues no dynamic credential. Each resolve signs a JWT as the App and gets an installation token narrowed that way
(`POST /app/installations/{id}/access_tokens`); the token is sealed in its lease, and the lease
ending (revoked, expired or swept) ends the token (`DELETE /installation/token`). GitHub ends one
after an hour on its own, so a link's `ttl_minutes` is 60 at most, and a lease can't be renewed:
resolve again for a new token. An App is deleted only once no key links to it and no lease holds a
token of it.
### GCP and Azure
Short-lived GCP and Azure access tokens for each lease, as Vault's GCP and Azure engines give, with
no key of the customer's stored anywhere: **roll is an OpenID Connect issuer**, and the customer's
cloud trusts roll's token for one project the way it trusts GitHub Actions' tokens.
- **The issuer** is `<rolld's public URL>/v1/secrets/oidc` (`ROLL_CODE_PUBLIC_URL`; the clouds must
  reach it over HTTPS). Its discovery document and keys (`…/.well-known/openid-configuration`,
  `…/jwks`) are public. Tokens are RS256 (Azure takes nothing else), live five minutes, and carry
  `sub = roll-secrets:<project>` (and `project`). The signing key (RSA 2048) is made at startup,
  sealed with the deployment key, and shared by every node; every published key verifies, and the
  public routes read only public halves. After a deployment-key rotation it's resealed like
  projects' keys (health's `resealed` counts it). The signing key itself rotates too (below,
  "Rotating the issuer's key"), and roll's other products get tokens of their own from it (below,
  "roll's tokens for other products"). It signs clouds' and apps' tokens, never the audit log's
  digests: those have a key of their own ("Tamper evidence", "The digest key"), so a leak of one
  forges nothing the other signs, and pulling one touches nothing the other vouches for.
- **GCP**: a workload identity pool provider for roll's issuer whose attribute condition pins
  `assertion.sub == "roll-secrets:<project>"`, and a service account that lets that principal
  impersonate it (`roles/iam.workloadIdentityUser`). For an app's instances, pin the whole
  `roll-apps:<project>:<service>:<env>` subject (or `assertion.environment == "production"` next to
  the service), never a prefix match. Register it with `POST …/cloud-accounts {name,
  cloud: "gcp", audience: "//iam.googleapis.com/projects/<number>/locations/global/workloadIdentityPools/<pool>/providers/<provider>",
  service_account}`. Each lease: STS token exchange, then `generateAccessToken` for the service
  account, for the lease's TTL plus five minutes (an hour at most).
- **Azure**: an Entra app with a federated credential for roll's issuer, subject
  `roll-secrets:<project>`, audience `api://AzureADTokenExchange` (for an app's instances, one
  federated credential per exact `roll-apps:…:<env>` subject; flexible credentials' wildcards on
  the environment are the same mistake as `*`). Register it with `{name, cloud:
  "azure", tenant, client_id, scope?}` (`https://management.azure.com/.default` by default). Each
  lease: client credentials with roll's token as the assertion.
- **The trust must name this project.** Registering an account (admin) first exchanges a token for a
  made-up project: one the cloud takes is refused, naming the condition to add, so no tenant can
  register (and use) another customer's account that trusts roll. Only a definite refusal
  (`invalid_grant`, `PERMISSION_DENIED`, `AADSTS70021`…) passes; a timeout or an outage fails the
  registration. Then this project's token must work.
- A key links to an account's `access_token` in `dynamic` mode, with a lease of 55 minutes at most
  (so it ends before its token; a longer one is refused when it's linked). A token can't be ended
  early or extended: a lease that ends leaves it valid until it expires, an hour at most; resolve again for a
  new one. An account a key links to can't be deleted. `roll secrets clouds ls` prints the issuer and
  subject to trust; `roll secrets clouds add-gcp` / `add-azure` register one.
#### roll's tokens for other products
Other roll products get tokens from the same issuer, in process only (no route signs one):
`Secrets::issue(subject, aud, ttl)`. The first is roll apps: each instance of a service gets one
(as Vercel's OIDC federation gives each deployment), so an app logs in to a cloud, or to roll
secrets, with no key of its own (docs/apps/README.md; apps delivers the token to its instances).
- **Subjects.** `Subject::Preview {project, preview, service}` is a preview's own service's (roll
  previews' `roll.toml` services, docs/previews.md): `sub = roll-previews:<project>:<preview>:<service>`,
  in the preview's environment (`pv-<id>`), with the claims `project`, `preview_id`, `service`,
  `environment` and `preview: true`. Its prefix is never an app's, so a trust on an app's subject
  can't match a preview; roll writes no trust that matches every preview of a service (a customer
  who wants one writes a condition on `roll-previews:<project>:*:<service>` themselves). It's
  refused here for an untrusted preview, decided from its environment's own `trusted`, and for any
  environment that isn't a preview's (a standard one named `pv-…` gets none); rolld's
  `PreviewIssuer` asks that the project stands for the service's repo; each issue is audited as
  `preview:<preview>:<service>`, never the token (`a_previews_service_gets_a_token_of_its_own_and_a_forks_none`).
  `Subject::App {project, service, env}` is `sub =
  roll-apps:<project>:<service>:<env>`, plus the claims `project`, `service` and `environment` for
  clouds' attribute mapping (GCP's `attribute.service = assertion.service`; AWS and Azure match
  `sub`). The project and the service are ids (a-z, 0-9,
  `_`, `-`), the environment a slug, so no part holds a `:` and a trust on one `sub` names one
  environment of one service. Other claims are `iss`, `aud`, `iat`, `nbf`, `exp` and a random
  `jti`.
- **Lifetime and audience.** A token lives the `ttl` asked for, an hour at most (a longer one is
  cut to an hour). The audience is the caller's choice (`sts.amazonaws.com`, a GCP pool provider,
  `roll`), 1–256 characters.
- **Only for a service its project stands for.** rolld's `ForApps::issue` (roll apps'
  `SecretSource::issue`) asks the workspace's trust, as a deploy's secrets do
  (`Workspace::trusts`): the operator's projects stand for their services, a person's only for
  their own. Otherwise it's an error, and no token.
- **Never for an untrusted preview.** `Secrets::issue` signs only for an environment the project
  has (not expired), and refuses an ephemeral one that isn't `trusted`: previews of a fork's pull
  request or other outside code (`pv-…`). Where a deploy's secrets give such a preview a narrowed
  read, the issuer gives it nothing, so fork code never holds a token that says roll vouches for
  the service. A trusted (vetted) preview gets one, under its own slug.
- **Trust the exact environment.** The `env` part of `sub` and the `environment` claim are the
  environment's real slug, so a preview's token never reads as production's. Write a cloud's trust
  on the exact subject (`roll-apps:<project>:<service>:production`), never
  `roll-apps:<project>:<service>:*`: a wildcard takes every trusted preview's token too. The AWS,
  GCP and Azure examples above say how.
- **Audit.** An app refreshes its token often, from every instance, so a row per token would bury
  the log: the first token per subject, audience and hour is an `oidc.issue` row in the project's
  log (actor `app:<service>`, the environment, the audience and the lifetime), and the rest of the
  hour only count (`oidc_issued`: subject, audience, hour, tokens; kept two days). The token is
  never logged.
- **Logging in to roll secrets with one.** A workload identity whose `issuer` is roll's own
  (`<public URL>/v1/secrets/oidc`) and whose `subject` is exactly one
  `roll-apps:<this project>:<service>:<env>` takes an instance's token: an app reads its project's
  secrets with no roll token in its settings. Its tokens are checked against roll's keys in
  process (roll's JWKS is never fetched over HTTP, and no `jwks` is pinned); the token's subject
  and its `project` claim must name the identity's project, so a subject of another project is
  refused when the identity is made and again at login.
#### Rotating the issuer's key
The signing key rotates every 90 days (`ROLL_SECRETS_OIDC_ROTATE_DAYS`, at least 3), run by the
sweeper:
- **Published before it signs.** When a rotation is due (the current key has signed for the
  period less two days), the next key is made, published in the JWKS at once, and signs from two
  days later (`issuer::PUBLISH_AHEAD_MS`): clouds cache JWKS (Azure for a day), and a token
  signed by a key they haven't fetched yet would be refused. The insert is the claim: it happens
  in a write that finds no key of roll's waiting, so one node makes it.
- **The old key stays until its tokens expire.** From then on the new key signs. The one it
  replaced stays in the JWKS for two hours more (`issuer::RETIRE_AFTER_MS`: the longest token, an
  hour, and an hour's margin), then leaves it (`retired_at`) and never signs again.
- **Retired keys still check legacy digests.** Before the digest key, the issuer key signed the
  audit log's digests. A retired key stays (sealed, as before), and the digest JWKS's `legacy`
  carries the public halves of the issuer keys that were roll's when the digest key was first made,
  so `audit verify` (and `--file`, with the digest JWKS alone) still checks the digests they signed.
  A key made since never counts: it never signed a digest.
- **Only roll's keys.** As before, only a row whose sealed private key opens with the deployment
  key and matches its public half signs, is published, or holds a rotation back.
- **Now.** `POST /v1/secrets/issuer/rotate` (the operator's; `roll secrets issuer rotate`) starts
  a rotation at once: the next key is published now and signs two days later, as a scheduled one.
  With a key already waiting, it answers that one. `{kid, signs_from}`.
- **An emergency.** For a key that may have leaked, `{"now": true, "retire": "<kid>"}` (`roll
  secrets issuer rotate --now --retire KID`; the operator's, and both or neither) makes a new key
  that signs at once and takes `<kid>` out of the JWKS in the same write (`retired_at`,
  `pulled_at`): tokens it signed stop verifying as soon as a verifier fetches the JWKS again, and
  it never signs again. A kid that isn't one of roll's keys in the JWKS is a 404. The cost is the
  two days' notice: a cloud that cached the JWKS refuses the new key's tokens until it fetches
  again (Azure: up to a day). `GET /v1/secrets/health`'s `issuer_pulled` names each key pulled in
  the last 30 days (`{kid, pulled_at, detail}`), and a cloud trust or verifier that pinned it
  rather than reading the JWKS must be given the new key. No digest rests on it: since the digest
  key it signs none, and in the same write it leaves the digest keys' `legacy` list, so the legacy
  digests it signed before vouch for nothing again. Each is covered by the next digest under the
  digest key (signed within the hour of the upgrade), so `audit verify` stays `ok`; it lists the
  pulled kid in `pulled`, `countersigned` by that digest.
- **A retired key.** A key the schedule retired is out of the JWKS and never signs again, but
  stays on the digest keys' `legacy` list. If it may have leaked, the same call pulls it
  (`--now --retire KID`): no new key is needed, so none is made (`kid` and `signs_from` are null).
  It's marked `pulled_at` and leaves the `legacy` list in one write, with the same audit row and
  `issuer_pulled` finding. A key pulled already is a 409.
- **Audited.** Each operator's rotation, either kind, is an `issuer.rotate` row (actor
  `operator`, or an admin account's person with `as_operator`) in every project's audit log: the
  key signs for all of them.
### Kubernetes service-account tokens
A short-lived token of a Kubernetes service account for each lease, as Vault's Kubernetes secrets
engine gives, so a pod, a CI job or a person gets cluster access for minutes rather than a token
that never expires.
- **Register a cluster** (`POST …/kubernetes {name, api_url, ca_pem?, token, namespaces,
  cluster_wide?}`, `admin`; `roll secrets kubernetes-clusters add NAME API_URL --namespace NS…
  [--cluster-wide] [--ca FILE]` with the token on stdin, or the dashboard's Credentials tab). `token` is a service account token roll manages the cluster with: for
  links to existing service accounts it needs `create` on `serviceaccounts/token` in the namespaces
  links name, and nothing more (a ClusterRole with that one rule, bound per namespace); links with
  `role_rules` need more (["Generated roles"](#generated-roles), below). `api_url` is the API server's `https://`
  URL. It's a URL the tenant chose, so every call goes through rolld's guarded client: public
  addresses only, no redirects, a 15 s timeout, a bounded answer. `ca_pem` is the cluster's CA
  (PEM), when its API server's certificate isn't publicly trusted (most self-managed clusters,
  EKS, GKE): then that cluster's calls trust only it, and nothing else's calls trust it. The token
  and the CA are sealed with the project's data key; the answer (`KubernetesCluster`) shows the
  URL and whether there's a CA, never either. Registering calls `GET /api` with the token first:
  the address, the TLS trust and the token must all work. A cluster a key links to, or with a
  lease still live, can't be deleted (409).
- **Where its links may reach** is the registration's, as Vault's roles carry
  `allowed_kubernetes_namespaces` (https://developer.hashicorp.com/vault/api-docs/secret/kubernetes):
  linking a key to the cluster takes `admin` on that key's folder only, so a folder admin chooses
  only inside what the project admin allowed.
  - `namespaces` (required, 1 to 64): the namespaces links may name, each a name (`ci`), a prefix
    and `*` (`team-*`: `team-a`, `team-b`…), or `*` for any.
  - `cluster_wide` (default `false`): whether links' `role_rules` may make cluster-wide roles.
    A namespace allowed lets links use any existing service account in it, with the roles it has
    in the cluster: allow only namespaces whose accounts any of the project's folder admins may use.
  - A link outside them is refused when it's written (400 naming the cluster), and again at each
    issue (a problem on the resolve), so narrowing the cluster stops links already set.
  - `PATCH …/kubernetes/{id} {namespaces?, cluster_wide?}` (`admin` on the project, as registering
    is; `roll secrets kubernetes-clusters set ID [--namespace NS…] [--cluster-wide true|false]`)
    changes them; `namespaces` replaces the whole list.
  - `PATCH …/kubernetes/{id} {token}` (`roll secrets kubernetes-clusters replace ID`, the token on
    stdin) replaces the admin token in place, before the old one expires: the API server's
    discovery takes it first. The registration is then the replacer's (its `created_by`, so its links act at their rights from then on; the audit row names both, and a workload identity's login can't replace it), as for a SaaS rotator's credential; a refused one is a 400 that changes nothing, and links keep working through it.
  - A cluster registered before allowlists (`namespaces: null`) still reaches any namespace,
    cluster-wide too, so the deploys that use it keep working; health flags it
    (`kubernetes_unscoped`) until a project admin sets its namespaces, which also sets
    `cluster_wide` to `false` unless that edit says otherwise.
- **Link a key** to the cluster in `dynamic` mode (the only mode), naming in the options either an
  existing service account or the rules of a role made per lease: `{kind: "kubernetes", ref:
  "kube_…", field: "token", mode: "dynamic", options}`, where `options` are:
  - `namespace`: the service account's namespace (a Kubernetes name), one the cluster allows.
  - `service_account`: an existing service account there; or
  - `role_rules`: Kubernetes PolicyRules (`[{apiGroups, resources, verbs, resourceNames?}]`, 1 to
    32 rules, at most 32 entries per list, Kubernetes' name rules; `""` is the core group and `*`
    is allowed where Kubernetes allows it; nothing else in a rule, so no `nonResourceURLs`) for a
    service account made per lease ([below](#generated-roles)). `service_account` and
    `role_rules` are exclusive: a link with both, or neither, is refused when it's written (400).
  - `cluster_wide`: with `role_rules`, a ClusterRole and ClusterRoleBinding rather than a Role and
    RoleBinding (default `false`; only on a cluster that allows `cluster_wide`).
  - `audiences`: up to 10 audiences for the token (the API server's own when unset).
  - `ttl_minutes`: the lease's TTL (15 to 1440).

  Each resolve that asks for
  dynamic credentials calls the TokenRequest API (`POST
  /api/v1/namespaces/{namespace}/serviceaccounts/{service_account}/token`, `expirationSeconds` the
  lease's TTL, `audiences` when set, else the API server's own) and records a lease. The fields are
  `token` (the credential), and `api_url` and `ca` (plain, from the registration), so a pod or a
  CI job can build a kubeconfig; keys of one environment linked to the same cluster with the same
  options share one token. Code nobody vetted (checks, sandboxes, previews) never gets one, as with
  every dynamic link.
- **An existing account's token lives until its expiry.** A bound service-account token can't be
  revoked on its own: ending a lease (`DELETE …/leases/{id}`, or its expiry) records the
  revocation, and the audit row says the token still works until it expires. So keep `ttl_minutes`
  short: 15 minutes at least (roll's floor; Kubernetes' own is 10), a day at most, and leases don't
  renew (resolve again). roll never hands out a token the API server made to outlive its lease. To
  cut access at once, delete the service account or its RoleBinding in the cluster, or use
  `role_rules`. Errors name the cluster's host, the step and the status (with roll's hint for 401,
  403, 404 and 409), never a token or the API server's message.

#### Generated roles
With `role_rules`, as Vault's Kubernetes secrets engine's generated role rules, each lease gets a
service account of its own, and **revoking the lease ends its tokens**. Each issue:
1. creates a ServiceAccount `roll-<lease>` in `namespace` (`<lease>` is the lease id without its
   `lse_` prefix; `automountServiceAccountToken: false`);
2. creates a Role `roll-<lease>` there with the rules, or a ClusterRole if `cluster_wide`;
3. creates a RoleBinding `roll-<lease>` binding it to the account, or a ClusterRoleBinding;
4. asks TokenRequest for a token of that account, for the lease's TTL.

Every object is labelled `app.kubernetes.io/managed-by: roll-secrets` and `roll.sh/lease: lse_…`,
so leftovers can be found (`kubectl get sa,role,rolebinding,clusterrole,clusterrolebinding -A -l
app.kubernetes.io/managed-by=roll-secrets`). If a step fails, roll deletes what that issue already
made (outside any database transaction) and the resolve reports the step and the status
(`kube.example answered 403 to creating the RoleBinding roll-… in ci: the admin token may not do
this (it needs create on rolebindings)`), never a token; if a delete fails too, the error says so
and names the label. Revoking the lease (`DELETE …/leases/{id}`, its expiry, or its secret,
environment or project going) deletes the binding, the role and the account, in that order: the
permissions go first, then the account, and with it every token it had. A 404 counts as already
gone; any other failure keeps the lease due, and the sweeper retries it, as with every product.

The admin token then needs to create and delete ServiceAccounts, Roles and RoleBindings in the
namespaces links name. Kubernetes' escalation check also means it can only grant what it holds
itself, unless it has `escalate` (to create a Role with rules it doesn't hold) and `bind` (to bind
one) on `roles`. The minimal RBAC for roll's admin service account (here `roll-secrets` in
`roll-system`), bound in each namespace links name:

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: roll-secrets
rules:
  # Tokens (every kubernetes link).
  - apiGroups: [""]
    resources: ["serviceaccounts/token"]
    verbs: ["create"]
  # Generated roles (role_rules links).
  - apiGroups: [""]
    resources: ["serviceaccounts"]
    verbs: ["create", "delete"]
  - apiGroups: ["rbac.authorization.k8s.io"]
    resources: ["roles", "rolebindings"]
    verbs: ["create", "delete"]
  # Grant rules roll's account doesn't hold itself. Leave this out and role_rules may only
  # name permissions roll's account has in that namespace.
  - apiGroups: ["rbac.authorization.k8s.io"]
    resources: ["roles"]
    verbs: ["bind", "escalate"]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding        # one per namespace links name
metadata:
  name: roll-secrets
  namespace: ci
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: ClusterRole
  name: roll-secrets
subjects:
  - kind: ServiceAccount
    name: roll-secrets
    namespace: roll-system
```

Bound per namespace, `escalate` and `bind` reach only that namespace. `cluster_wide` links need
cluster-scoped permissions too, which make roll's account able to grant anything in the cluster;
give them only where that's intended:

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: roll-secrets-cluster-wide
rules:
  - apiGroups: ["rbac.authorization.k8s.io"]
    resources: ["clusterroles", "clusterrolebindings"]
    verbs: ["create", "delete"]
  - apiGroups: ["rbac.authorization.k8s.io"]
    resources: ["clusterroles"]
    verbs: ["bind", "escalate"]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata:
  name: roll-secrets-cluster-wide
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: ClusterRole
  name: roll-secrets-cluster-wide
subjects:
  - kind: ServiceAccount
    name: roll-secrets
    namespace: roll-system
```

(The account itself still lives in `namespace`, so the namespaced ClusterRole above is bound
there too.) roll doesn't sweep leftovers on its own yet: a lease is revoked through its handle, and
the labels are for an operator's `kubectl delete -l roll.sh/lease=…`.
### Certificates
A project's own certificate authority, as Vault's PKI engine and Infisical's PKI give: short-lived
TLS certificates for services (mTLS between them), with no CA to run.
- `POST …/cas {name, domains, allow_ip?, max_days?, environments?}` (admin; `roll secrets cas add NAME --domain
  svc.internal`, the Keys & certificates tab) makes an ECDSA P-256 key and a self-signed certificate for ten
  years. The key is sealed with the project's data key, bound to the CA, and never leaves roll; the
  certificate (`GET …/cas`, `roll secrets cas cert NAME`) is what clients trust. It carries name
  constraints: only its domains, and IP addresses only where allowed (otherwise excluded), so a
  client that trusts it trusts nothing else. A domain is one of the project's own, never a
  top-level domain or a public suffix (`com`, `co.uk`, `github.io`: 400, as an SSH CA's
  `host_domains`): a CA for `com` would sign `github.com` for whoever installs it. A restore asks
  the same of each CA in the backup.
- The link kind `pki` has `certificate`, `private_key`, `ca` and `ca_chain` (one credential, PEM; `ca_chain`
  is the issuing CA's certificate and every one above it up to the root), with the
  certificate's names in `options.names` (a list, or comma-separated; the dashboard's Link dialog
  asks): DNS names under the CA's domains, a wildcard one level under one, or IP addresses where
  allowed; anything else is refused, naming the domains. `dynamic` gives each lease its own
  certificate for the lease's TTL plus five minutes; `managed` stores one and rotates it every
  `rotate_days` (required, and at most half the CA's `max_days`; the Link dialog asks), valid for
  twice that, so a rotation always comes first. Both are at most `max_days` (90 by default, 397 at
  most) and never past the CA's own end. A link's names and rotation are checked when it's written.
  Linking a CA takes what `…/sign` takes, `write` on the whole project (a certificate for
  `api.svc.internal` is good wherever that name is served, so an admin of `development` alone can't
  mint production's), unless the CA lists `environments` (`--environment`): it then links only in
  those (any other is a 400), each by whoever may write that environment (and, as every link,
  administer the key's folder). A change to a key that
  keeps such a link asks the same (its writer vouches for the link). Each issue asks it again of
  whoever wrote the link (`linked_by`, kept through later changes and rotations), as they are now
  (`maker_reaches`): a dynamic lease's, and a managed certificate's at every rotation, scheduled or
  asked with `…/rotate`. Someone removed or demoted stops issuing at once: a refused rotation
  issues nothing, and stays on Health as a failing rotation (`rotation_failing`) until someone
  who may links the key again.
  Certificates are for servers and clients both (`serverAuth`, `clientAuth`; the key only signs),
  with a random 128-bit serial.
- `POST …/cas/{id}/sign {csr (PEM), days? | ttl_minutes?, environment?}` (`write` on the CA, a
  rule naming it, below; or `write` on the project; or, for a CA that lists `environments`,
  `write` on the one of them `environment` names, as linking it there: one it doesn't list is a
  400, and a CA that lists none takes the project's whatever `environment` says; audited with the
  environment and the CA's name and id; `roll secrets cas sign NAME req.csr
  [--days N] [--chain] [--environment E]`) signs a CSR, for a device or a service mesh that keeps
  its own private key. The request's signature is checked, then only its public key and its
  subjectAltName names (DNS names and IP addresses, each within the policy; the subject's CN isn't
  read) are taken: usages, lifetime (30 days, or the CA's `max_days` if shorter, by default; 5
  minutes to `max_days`) and everything else are the CA's own, whatever the CSR asks (being a CA
  itself, signing code). The CSR's key must match its signature (a P-384 key signed with SHA-384,
  not SHA-256). It answers `{certificate, ca, ca_chain, serial, names, not_after}`. Checked with
  OpenSSL's CSRs (P-256 and RSA): `openssl verify -x509_strict` passes against the CA. To keep a
  certificate on a machine or in a pod, made, written and renewed before it ends, use the local
  agent's `--cert` (["A local agent"](#a-local-agent)) or the injector's `cert.NAME` (["A
  Kubernetes injector"](#a-kubernetes-injector)): it calls this route with a key it makes itself.
- **A login kept for certificates** signs under its CA and does nothing else, as Vault's
  `pki/issue/<role>` policy or a cert-manager Issuer: a rule naming the CA as a part of the
  project, `{product: "secrets", resources: [{id: "<project>", index: "ca:<id>"}], actions:
  {write: "allow"}}` (`ca:*` every CA of the project, a few as `ca:a,ca:b`; docs/permissions.md,
  "Secrets' CAs"). `write` on a CA reaches only `…/cas/{id}/sign` (its other routes stay the
  project's), never a value, an encryption key or another CA, and no encryption key's rule (`*`,
  `pay*`) reaches a CA. It signs in the rule's environments (none: any), for an `environment` the
  CA lists if it lists any, and with none named only if the rule has no environments. Make one as
  an identity (`POST …/identities {…, sign_cas: ["ca_…"]}`, `roll secrets identities add …
  --sign-ca mesh`: 1–10 of the project's CAs by id, the CLI takes names; its logins get this rule
  in the identity's environments beside the rule of its `actions`, if it has any, and with none
  it has no folders), or a token (`roll secrets tokens create … --sign-ca mesh`, `POST
  /v1/access/tokens` with the rule). Its maker needs `write` where it signs, and keeps needing it
  (`maker_reaches`). An `ask` rule asks for each signing, and the approval names the CA
  (`prj_…/ca:<id>`).
- Every certificate a CA signs is listed until it expires (`GET …/cas/{id}/certificates`: serial,
  names, `csr`, `link` or `acme`, its end, who asked, when it was revoked; `roll secrets cas certs NAME`).
  `…/cas/{id}/revoke {serial, reason?}` (`write`, audited; `roll secrets cas revoke NAME SERIAL
  [--reason keyCompromise]`, the dashboard's Revoke) takes one back, a lost device's, say. `reason`
  is RFC 5280's: `keyCompromise` (relying parties distrust what the key signed after it was
  exposed), `caCompromise`, `affiliationChanged`, `superseded` or `cessationOfOperation`
  (`certificateHold` isn't taken: a revocation is for good). It's kept, carried by the CRL entry's
  `reasonCode` and OCSP's `revocationReason`, named in the audit row and in the listing; without
  one, neither carries a reason. roll revokes a lease's certificate
  when the lease ends and a managed one's when its grace runs out. The CA signs a CRL of the
  revoked certificates that haven't expired, good for an hour and signed at most once a minute per
  node (a revocation shows in that node's next one at once, another node's within a minute):
  `GET /v1/secrets/crl/{id}` (DER, `application/pkix-crl`; `?format=pem`), without a token, as any
  CRL is fetched. Every certificate names it in its CRL distribution point (rolld's
  `ROLL_CODE_PUBLIC_URL`). Checked with OpenSSL: `openssl verify -crl_check` refuses a revoked one
  (`certificate revoked`) and passes the rest. **OCSP** too, beside the
  CRL (RFC 6960), for clients that ask about one certificate rather than fetch lists:
  `POST /v1/secrets/ocsp/{id}` (the request's DER as the body) or `GET /v1/secrets/ocsp/{id}/<base64
  of the request>` (cacheable), without a token. A certificate is `good` while the CA lists it
  unrevoked, `revoked` with its time once revoked, `unknown` when the CA didn't sign it, it has
  expired or the request names another issuer; the CA signs each answer itself. The route is
  public, so its cost is bounded: nonces aren't echoed (RFC 8954 allows it, as large public CAs
  do), answers are kept a minute per node by the certificates asked about (a revocation drops the
  CA's), and a CA signs at most 50 fresh answers a second per node (`tryLater` beyond). An answer is
  good for ten minutes (`nextUpdate`; GET answers `max-age=60`, and `no-store` on anything but a signed answer): how long a revocation can take to
  reach a client that keeps answers. Every
  certificate names the responder (Authority Information Access). Checked with `openssl ocsp`:
  `good` and `revoked`, `Response verify OK`, over POST and over GET. Clients that
  don't check CRLs or OCSP still trust a revoked
  certificate until it ends, so lifetimes stay short. A CA a key links to can't be deleted, nor one
  with a revoked certificate still within its lifetime (its CRL must keep answering; a deleted
  project's CAs keep serving theirs until then too); deleting one leaves what it signed valid until
  it expires. One CA keeps at most 10,000 certificates from CSRs valid at once. Serials are
  random, positive and never start with a zero byte, so the serial a client shows is the one to
  revoke.
- **An intermediate under the customer's own root**, as Infisical and Vault chain theirs, for a
  team whose root stays offline or in AWS Private CA: `POST …/cas {…, intermediate: true}` (`roll
  secrets cas add NAME --domain svc.internal --intermediate`, which writes the CSR to stdout or
  `--csr FILE`) makes the key exactly as for a root and answers `status: "pending"` with a `csr`
  (PEM): the CA's subject, `CA:TRUE` with a path length of 0, `keyCertSign` and `cRLSign`, and its
  name constraints. A pending CA signs nothing (links, CSRs, ACME, CRL and OCSP all refuse).
  `PUT …/cas/{id}/chain {certificate, chain?, unconstrained?}` (admin, audited; `roll secrets cas
  chain NAME cert.pem [--chain chain.pem] [--unconstrained]`) installs what the root signed: `certificate` is the CA's own,
  `chain` every certificate above it up to and including the self-signed root, in any order (10 at
  most; 64 KiB and 256 KiB). It's taken only if the certificate carries the CA's key, is a CA's
  (`basicConstraints CA:TRUE`, `keyCertSign` and `cRLSign`, since roll signs its leaves' CRLs), is
  valid now, and verifies through certificates that are CAs, valid now and allow the path's length,
  up to a self-signed root.
  **It must be constrained.** The certificate, or one between it and the root, must carry a
  critical `nameConstraints` whose permitted DNS names are all within the CA's domains and, unless
  the policy has `allow_ip`, that excludes `0.0.0.0/0` and `::/0` (or permits IP ranges short of a
  whole family; CA/B Forum BR 7.1.2.5), in the same certificate. Otherwise roll's key would be a CA
  for every name or address under a root that every laptop and service trusts, so
  it's refused with a 400 that says what the signer dropped and how to keep it:
  - AWS Private CA's plain subordinate templates (`SubordinateCACertificate_PathLen0/V1`) drop a
    CSR's extensions. Issue it with `SubordinateCACertificate_PathLen0_CSRPassthrough/V1` (or
    `…_APIPassthrough/V1` with the constraints in the API passthrough).
  - `openssl ca` copies none by default (`copy_extensions = none`). Set `copy_extensions = copy`,
    or put
    `nameConstraints = critical,permitted;DNS:svc.internal,excluded;IP:0.0.0.0/0.0.0.0,excluded;IP:0:0:0:0:0:0:0:0/0:0:0:0:0:0:0:0`
    in the extension section (without the two `excluded;IP` parts for a CA with `allow_ip`).

  A root that constrains this CA some other way (a policy outside the certificate) can install it
  with `unconstrained: true`: the CA then answers `unconstrained: true` (the dashboard marks it),
  and the audit row says so. That's asked again at every install, renewals too.
  Name constraints are taken as signed: the CA's domains narrow to what
  the certificate and every issuer below the root permit (a root that signs `prod.svc.internal`
  for a CA asked for `svc.internal` gives a CA for `prod.svc.internal`), IP addresses stay only if
  every one is permitted, and what a policy can't say (part of a domain excluded, subject-name
  limits) is refused. The same route renews an active intermediate (the same key, a new
  certificate; it only narrows; the constraint check runs again). Every certificate it issues answers `ca_chain` (the link field
  `ca_chain`, `TLS_CA_CHAIN`; `…/sign`'s answer; ACME serves the leaf then the chain), and never
  outlives it: links and CSRs are clamped to its end, a CSR asking for longer is refused naming
  the date, and a managed link's `rotate_days` is at most half of `max_days` or of what's left of
  the intermediate, whichever is shorter. CRLs and OCSP stay roll's, signed by the intermediate.
  Checked with webpki: a leaf verifies against the root through roll's intermediate.
- **Renewing a root.** A root lasts ten years; `POST …/cas/{id}/renew {rekey?, days?}` (admin,
  audited; `roll secrets cas renew NAME [--rekey] [--days N]`) gives it a new self-signed
  certificate with the same subject and name constraints, for `days` (ten years by default, at
  most). An intermediate renews when its parent signs it again (`…/chain`; 409 here).
  - **The same key** (the default): what the CA signed verifies against the old certificate and the
    new one alike (the same subject and key), so clients move to the new certificate whenever they
    next update their trust store, and nothing else changes.
  - **A new key** (`rekey: true`), when the old one has to go: the CA's key and certificate are new
    (`generation` counts the keys, from 1), and while the old root lasts roll cross-signs the two
    (the key rollover of RFC 4210: certificates with the same subject as issuer, which don't count
    against the roots' path length of 0). `cross_signed` is the new key's certificate signed by the
    old one, for clients that still trust only the old root; `previous[]` lists the old root
    (`generation`, `certificate`, `not_after`) with its `cross_signed`, the old certificate signed
    by the new key, for clients that trust only the new root and still meet older leaves. The old
    key stays sealed beside the CA until its certificate ends, and signs only what its own leaves
    are checked with: their CRL (the URL they name, `…/crl/{id}`; a later key's leaves name
    `…/crl/{id}?g=<generation>`) and OCSP answers about them (the responder signs with whichever
    key the request's issuer hash names). New certificates are signed by the new key and, while the
    old root lasts, come with `ca_chain` = the cross-signed certificate and then the old root, so a
    server that presents it after its own reaches clients that trust either root. Leaves the old
    key signed keep verifying against the old root until they end (a root's leaves live 397 days at
    most). A backup carries the older key too while its certificate lasts (with `generation` and both
    cross-signed certificates), and a restore checks each as a renewal made it (its root of the
    same name on that key, each cross-signature by the next key) before it takes it, so restored
    leaves keep CRL and OCSP answers signed by the key that issued them. A data key rotation
    re-encrypts the older key with the rest. An older key that doesn't open (a damaged row) is left
    out, said in the log with the CA and its generation: the CA still signs with its current key,
    and only that key's leaves go without answers. Their CRL is a 503 naming the key, never one
    signed by another key, which a client would refuse.
  - **If you pinned the old root** (a trust store, a mesh's CA bundle, a mobile app's pin):
    1. Renew with `--rekey` well before the old root ends.
    2. Add the new certificate (`roll secrets cas cert NAME`, or the answer) to every trust store
       beside the old one; don't remove the old yet.
    3. Servers whose clients haven't moved present `ca_chain` (`TLS_CA_CHAIN`) after their own
       certificate: a linked key gets it on its next issue or rotation; a device that sent a CSR
       gets it from `…/sign`'s answer.
    4. Wait until every client trusts the new root and the old root's leaves have rotated (managed
       links rotate every `rotate_days`; CSRs and ACME certificates end within `max_days`).
    5. Remove the old root from trust stores. Pins on the key itself (an SPKI pin) change with
       `--rekey` and not with a same-key renewal: pin both keys during the move.

  Checked with webpki: after a same-key renewal an older leaf verifies against the new certificate;
  after a rekey it verifies against the old root alone and against the new root through
  `previous[].cross_signed`, a new leaf verifies against the new root alone and against the old root
  through `ca_chain`, and each key's CRL verifies against its own root.

#### Getting certificates where TLS terminates

A managed `pki` or `public_cert` key's certificate can go where TLS terminates (a load balancer, a CDN), as
Infisical syncs its certificates to ACM, Key Vault and Cloudflare: a **certificate sync** ("Syncs")
pushes the key's current certificate, its private key and `ca_chain` on issue and again on every
rotation (the rotation is a change of the folder, so the sync is due within seconds), retried every 5
minutes after a failure like any sync. Each push replaces the same object at the target, so a
listener or a hostname keeps serving it; what the target calls it is the sync's `remote_id`.

- `POST …/syncs {environment, path?, kind, target, keys: ["TLS_CERT"]}` (`roll secrets syncs add
  aws-acm --target region=us-east-1 --target role=certs --keys TLS_CERT`, the Syncs tab's
  Certificates group; `syncs ls` shows `remote_id`). `keys` names one key of that folder, its own (not imported
  or inherited), linked `managed` to one of the project's CAs or public certificates: any other key, more than one, a
  `prefix` or a dynamic link is refused when the sync is made, and checked again before each push.
  Which field the key links doesn't matter: the push takes every part of its credential, which
  every key linked to the same certificate shares. So it's refused (400 when it's made, an error at
  each push) when any of those keys is `sensitive`: a sync on `TLS_CERT` would otherwise send a
  sensitive `TLS_KEY`'s private key out of roll. A key the resolver refuses is never pushed, a
  forced `…/run` included.
- **Who.** Making one needs `admin` on the folder, as any sync, and `reveal` too: it sends a
  private key out of roll. Like every sync it pushes as its maker's access now (`sync:<id>`), so a
  maker who can no longer reveal the key, or make the sync, stops it.
- **Never an untrusted environment.** An ephemeral environment that isn't trusted (a fork's
  preview) can't have one: code nobody vetted never sends a private key out.
- **The private key** goes only into the request to the target, over TLS. It's never in the audit
  row (`sync.push` names the key and `remote_id`), an event, an error (errors carry the platform's
  status and error code, never its message), a log or a `Debug`.

| Kind | Target | At the target |
| --- | --- | --- |
| `aws-acm` | `{region, role}` | `ImportCertificate` (certificate, key, chain), tagged `managed-by=roll-secrets` and `roll-sync=<id>`; each rotation re-imports to the ARN the first import answered, so listeners keep it. An ARN deleted at AWS (ACM won't delete one in use) is imported anew. |
| `azure-keyvault-cert` | `{vault, certificate, tenant_id, client_id, client_secret_key}` | `POST /certificates/{certificate}/import` with one PEM (certificate, chain, key; `application/x-pem-file`), tagged `managed-by=roll-secrets`: each push is a new version. A certificate of that name without the tag is someone else's: roll never writes to it. |
| `cloudflare-cert` | `{zone, token_key}` | `POST /zones/{zone}/custom_certificates` once (`sni_custom`, `bundle_method: force`, the chain as given), then `PATCH …/{id}` on each rotation; one deleted at Cloudflare is made again. |

- **AWS signs in as a project role** (`…/aws-roles`, "AWS"), assumed for each push for 15 minutes
  (by roll's issuer or its ExternalId, whichever the role trusts): no AWS key is stored for the
  sync. The role's maker must still be able to manage the project. It needs
  `acm:ImportCertificate` and `acm:AddTagsToCertificate` (and `acm:DeleteCertificate` for
  `remove=true`, below).
- **Hosts come from names, never URLs.** ACM is `acm.<region>.amazonaws.com` (`region` is
  `[a-z0-9-]`), Key Vault `<vault>.vault.azure.net` (3–24 letters, digits and `-`), both through
  rolld's guarded client (`roll_net::PublicOnly`, no redirects); Cloudflare is
  `api.cloudflare.com` only (`zone` is 32 hex characters). Key Vault signs in as a service
  principal (client secret in `client_secret_key`, as `azure-key-vault`); Cloudflare with a token
  (SSL and Certificates: Edit) in `token_key`.
- A public client trusts a certificate only if its CA is public; a project CA's certificates are
  for clients that trust that CA (internal load balancers, mTLS between services, Cloudflare's
  origin pulls).
- **Deleting the sync leaves the certificate and its private key at the target**, valid until the
  leaf ends (up to the CA's `max_days`) and never rotated again. The `sync.delete` audit row names
  `remote_id`. `DELETE …/syncs/{id}?remove=true` (`roll secrets syncs rm ID --remove`, the delete
  dialog's "also remove it from …") deletes it there first, as the sync's maker with the sync's own
  credentials, and deletes the sync only once that worked:
  - `aws-acm`: `DeleteCertificate`. ACM won't delete a
    certificate something still serves (a load balancer, CloudFront, API Gateway): that's a 409
    `in_use`, and the sync stays, with the error, until they use another certificate.
  - `azure-keyvault-cert`: deletes the certificate, every version, only if it carries roll's tag.
    A vault with soft delete keeps it recoverable for its retention days; purge it there if it must
    go at once.
  - `cloudflare-cert`: deletes the custom certificate by its id.

  Already gone at the target counts as removed. Any other failure at the target is a 502 and keeps
  the sync with the target's error. `remove=true` on a sync that pushes values is a 400: those leave what they
  pushed, as below.

### ACME
Each CA is an ACME server (RFC 8555), as Vault's PKI is: cert-manager, certbot, Caddy and lego get
its certificates with no roll client and no roll token. Its directory is
`<ROLL_CODE_PUBLIC_URL>/v1/secrets/acme/{ca}/directory` (the CA's ACME panel, `roll secrets cas acme
eab ls NAME`).
- **External Account Binding, always.** An admin of the CA's project makes a binding (`POST
  …/cas/{id}/acme/eab {label?, names?, days?}`, audited; `roll secrets cas acme eab add NAME
  [--name D…] [--days N] [--label L]`, the ACME panel's New binding): a key id (`eab_…`) and an
  HMAC key, shown once and kept sealed with the project's data key. A binding is tied to its CA and
  optionally to narrower `names` (each takes itself and every name under it, within the CA's
  domains) and an end. An account is made only with a binding's MAC over its own key, and acts with
  that binding's names. Every request of an account looks its binding up, never cached: revoking it
  (`DELETE …/acme/eab/{id}`, `roll secrets cas acme eab rm NAME ID`, the panel's Revoke), its end,
  or its maker no longer reaching the project (as with tokens they made) stops the account at once.
  A binding made from an admin account's session is the person's (`created_by` their `usr_…`):
  demoted, disabled or offboarded, their bindings stop unless they still manage the project.
  One binding makes at most 50 accounts (the same key in several clusters is fine); a CA has at most
  200 live bindings.
- **Names.** Every name of an order is within the CA's policy and the binding's names, or the order is
  refused (`rejectedIdentifier`). Then each is proven:
  - `http-01`: roll fetches `http://<name>/.well-known/acme-challenge/<token>` through rolld's
    guarded client: public addresses only (`roll_net::PublicOnly` and the literal-address check; a
    deployment with `ROLL_CODE_WEBHOOK_ALLOW_PRIVATE` reaches private ones), port 80, no redirects
    followed, no proxy, 10 seconds, 8 KiB read at most. Not for wildcards.
  - `dns-01`: roll looks up `_acme-challenge.<name>` TXT through public DNS (Cloudflare's resolvers,
    not the fleet's own, so a private zone can't answer for a name; the system resolver where
    private addresses are allowed), nothing cached, 10 seconds, 32 records read at most.
  - `tls-alpn-01` (RFC 8737): roll resolves the name through the same guard as `http-01` (public
    addresses only, unless `ROLL_CODE_WEBHOOK_ALLOW_PRIVATE`), connects to that address on port 443
    only and makes one TLS 1.2+ handshake with SNI the name and ALPN `acme-tls/1`, all within 10
    seconds. The server must choose `acme-tls/1`; its certificate (self-signed by design, so any is
    taken that parses and is 16 KiB at most, while the handshake's own signatures are still
    checked) must have exactly one subjectAltName, the name, and the critical
    `id-pe-acmeIdentifier` extension (1.3.6.1.5.5.7.1.31) holding an OCTET STRING of SHA-256 of the
    key authorization. Not for wildcards or IP addresses.
  - **Reused authorizations.** A new order for a name the account already proved reuses that
    authorization, as Let's Encrypt does (cert-manager expects it): the same account, CA and
    identifier, the same `wildcard`, valid, with an hour or more left. The order lists it in
    `authorizations` and is `ready` without a challenge. Reusing never extends an authorization (a
    day from when it was made); the order ends with the earliest of its authorizations.
  - **Pre-authorized names** (`PATCH …/cas/{id}/acme {pre_authorize: true}`, `roll secrets cas acme
    pre-authorize NAME on`, the panel's checkbox; off by default, audited): every name an account's
    binding takes is valid at once, with no challenge. Most internal names resolve to private
    addresses roll's fleet can't reach, so this is the mode internal clusters (cert-manager inside a
    VPC) use. **The binding's HMAC key is then the whole proof**: whoever holds it gets certificates
    for every name the binding takes. Give each cluster its own binding with only its names, and an
    end. Turning it off deactivates, in the same write, the authorizations it made that no challenge
    proved: an order after that proves its names, whatever it reused before.
- **Finalize** first checks the order's names against the CA's policy and the account's binding again
  (`unauthorized` if either no longer takes one: an order, or an authorization it reuses, may
  predate the change; a revoked binding stops every request), then goes through the same path as
  `…/cas/{id}/sign`: the CSR's signature is checked and only its public key and names are taken
  (exactly the order's names); usages and lifetime (30 days, or the
  CA's `max_days` if shorter) are the CA's. The certificate is recorded with `source: "acme"` (the
  CA's list, its CRL and OCSP have it) and `issued_by: "acme:<binding>"`, and audited
  (`ca.acme.issue`, naming the binding and its maker) in the write that makes the order valid.
  `revoke-cert` takes a certificate issued over ACME, signed by the account that ordered it or with
  the certificate's own key (`ca.revoke`, audited); it's on the CRL at once. Its `reason` (an RFC
  5280 code) is kept, `keyCompromise` when the certificate's own key asks without one, and the CRL
  entry (`reasonCode`) and OCSP's `revoked` carry it (and a backup).
- **What's checked.** Requests are flattened JWS signed with ES256 (P-256) or RS256 (2048 bits or
  more); `none`, HMAC and anything else are refused (`badSignatureAlgorithm`). The `url` in the
  protected header must be the request's own; each request carries a nonce roll made within the hour
  (a MAC with a deployment-wide key, so handing one out writes nothing) and used once (stored until it
  would expire). `key-change` takes the old key's request wrapping the new key's. A request is 64 KiB
  at most, an order 100 names, an account 300 orders a day. Orders and their authorizations last a
  day (an order reusing an authorization ends with it); used nonces, old orders, authorizations no
  live order lists and expired certificates' rows go in the sweep. Errors are RFC 8555
  problem documents (`urn:ietf:params:acme:error:*`) and never hold key material. State lives in the
  database: any node of a fleet answers any request; claiming a challenge or an order, using a nonce
  and issuing are each one write, and challenges are checked outside any transaction.
- The routes are outside the gate (`/v1/secrets/acme` is public in rolld's auth rules, as the CRL is):
  `directory` (GET), `new-nonce` (HEAD, GET), and POSTs to `new-account`, `acct/{id}`,
  `acct/{id}/orders`, `new-order`, `order/{id}`, `order/{id}/finalize`, `authz/{id}`, `chall/{id}`,
  `cert/{serial}`, `revoke-cert` and `key-change`.

cert-manager (inside the cluster, pre-authorized names), after `roll secrets cas acme eab add
internal --name svc.internal --label cluster-a` printed the key:

```sh
kubectl -n cert-manager create secret generic roll-internal-eab --from-literal secret=<HMAC key>
```

```yaml
apiVersion: cert-manager.io/v1
kind: ClusterIssuer
metadata:
  name: roll-internal
spec:
  acme:
    server: https://api.roll.example/v1/secrets/acme/ca_example/directory
    privateKeySecretRef:
      name: roll-internal-acme-account
    externalAccountBinding:
      keyID: eab_example
      keySecretRef:
        name: roll-internal-eab
        key: secret
    solvers:            # cert-manager needs one; pre-authorized names never use it
      - http01:
          ingress:
            ingressClassName: nginx
```

certbot and lego:

```sh
certbot certonly --server https://api.roll.example/v1/secrets/acme/ca_example/directory \
  --eab-kid eab_example --eab-hmac-key <HMAC key> --standalone -d api.svc.internal
lego --server https://api.roll.example/v1/secrets/acme/ca_example/directory --eab --kid eab_example \
  --hmac <HMAC key> --email ops@svc.internal --domains api.svc.internal --http run
```

Clients that check revocation (and TLS to the directory) trust rolld's public address as any HTTPS
client does; the certificates themselves chain to the CA's certificate (`roll secrets cas cert NAME`).

### EST
Each CA is an EST server too (Enrollment over Secure Transport, RFC 7030), as step-ca's and EJBCA's
are: routers and switches (Cisco, Juniper), Wi-Fi and 802.1X clients, IoT devices and printers on a
private network enrol with it where ACME can't prove a name. The device keeps its private key and
sends a CSR. Its base is `<ROLL_CODE_PUBLIC_URL>/v1/secrets/est/{ca}` (`roll secrets cas est ls
NAME`), and the same routes answer at RFC 7030's own path, `/.well-known/est/{ca}`, on rolld's host:
a client that builds that path itself (libest's `estclient` takes only a host, a port and the
`{ca}` label) works where rolld serves its host's root. Where rolld's public address has a path
(an API behind a CDN at `https://example.com/api`), use the `/v1/secrets/est/{ca}` base.
- **Enrolment bindings, always.** An admin of the CA's project makes one (`POST
  …/cas/{id}/est/bindings {label?, names?, days?, max_uses?, reusable?, count?, renew_same_key?}`,
  audited; `roll secrets cas est add NAME [--name D…] [--days N] [--uses N | --reusable | --count N]
  [--out FILE] [--label L] [--allow-new-key]`): an id (`est_…`, the username) and a password, shown
  once and kept sealed with the project's data key. A binding is tied to its CA and optionally to
  narrower `names` (each takes itself and every name under it, within the CA's domains), an end, and
  a cap on enrolments. Every request looks its binding up, never cached: revoking it (`DELETE
  …/est/bindings/{id}`, `roll secrets cas est rm NAME ID`), its end, its cap, or its maker no longer
  reaching the project as an admin (`maker_reaches`, as with ACME bindings) stops it at once.
- **One-time codes by default.** A new binding enrols once (`max_uses: 1`), as EJBCA's and
  step-ca's enrolment codes do: a password that leaks after its device enrolled enrols nothing more
  (403, "made all 1 of its enrolments"). Its device keeps renewing with it: a reenroll takes no use.
  More is the admin's explicit choice: `max_uses` 1–100,000 (`--uses N`), or `reusable: true`
  (`--reusable`) for no cap, which the audit row names. Bindings made before this default keep the
  cap they were made with (none, when none was given).
- **A fleet's codes in one call.** `count` (1–1,000; `--count N`) makes that many one-time bindings
  with the same label, names, end and renewal rule, each its own id and password, and answers a
  list of them (`max_uses` and `reusable` aren't taken with it). They share a `batch` id
  (`estb_…`), and the audit has one `ca.est.add` row naming the count and the batch. The CLI never
  prints a code when its output isn't a terminal: there, `--out FILE` is required, and writes a new
  file only its user can read (0600; on Windows an access list of the user and the Administrators),
  a CSV of `username,password,base`; `--json` then prints the bindings without their passwords. The
  dashboard's EST panel takes a number of codes too and saves them as such a file in the browser,
  never shown in the page; its list folds a batch into one row.
- **The CA's bindings.** A CA has at most 5,000 bindings that can still enrol (unrevoked, before
  their end, a use left); a spent one-time binding doesn't count, since it only renews its device.
  `GET …/cas/{id}/est` lists the newest 2,000 and the count of all (`total`). Give each device its
  own code with only its names and an end: the password is the whole proof.
- **HTTP Basic** (RFC 7030 §3.2.3): the binding's id and password. roll.sh sits behind a CDN that
  ends TLS, so a TLS client certificate never reaches rolld, and nothing here relies on one (nor on
  §3.5's `tls-unique` binding). A wrong password counts against the binding, durably and on every
  node: after 10 within 15 minutes, further wrong ones are answered 429 with `Retry-After` until
  those 15 minutes end. The right password still works then: it's 32 random bytes, so there's
  nothing to guess, and refusing it would let anyone who knows a binding's id lock its devices
  out. Credentials naming no binding of the CA count nothing
  (there's nothing to lock) and are a 401 like a wrong password.
- **Enrolling** (`simpleenroll`) goes through the same path as `…/cas/{id}/sign`: the CSR's
  signature is checked, then only its public key and its subjectAltName names are taken (the
  subject's CN isn't read), each within the CA's policy and the binding's names (403 naming the
  names it takes otherwise); usages and lifetime (30 days, or the CA's `max_days` if shorter) are
  the CA's. It takes one of the binding's uses, in the write that records the certificate (`source:
  "est"`, `issued_by: "est:<binding>"`: the CA's list, revocation, its CRL and OCSP have it) and the
  audit row (`ca.est.enroll`, naming the binding and its maker); a binding revoked or spent
  meanwhile issues nothing.
- **Reenrolling** (`simplereenroll`) takes the binding too (its cap aside: a renewal takes no use)
  and renews a certificate that binding enrolled, still valid, unrevoked and not renewed before,
  with exactly the CSR's names (DNS names and IP addresses, sorted; roll writes the subject from
  them, so the subject is the same too). The names are checked against the CA's policy and the
  binding's names again.
- **Proof of the old key.** RFC 7030 proves it with TLS client authentication by the old
  certificate (§3.3.2), as EJBCA and step-ca require; roll.sh's CDN ends TLS, so that never reaches
  rolld. No standard EST client proves the old key any other way: `fullcmc` (§4.3), a CMC request
  the old key signs, isn't in libest, step-ca's clients or most devices, and roll invents no header.
  So a binding renews onto the **same key only** (`renew_same_key: true`, the default for a new
  binding): the reenroll's CSR must carry the public key of the certificate it renews (roll keeps a
  hash of each EST certificate's key), and the CSR's self-signature, checked as on enrolling,
  proves the device holds that key. A different key is refused, 403 naming the rule ("renews onto
  the same key only"). Any client can do it with no TLS client authentication: libest's `estclient
  -r` keeps the key given with `-x` (without `-x` it makes a new one), `openssl req -new -key
  <the same key>` writes such a CSR, and devices' auto-renewal keeps its key unless set to
  regenerate one (Cisco IOS's `auto-enroll … regenerate`). A device that wants a new key enrols
  it (`simpleenroll`, one use; a spent one-time binding can't, so it gets a new code). A binding that allows a new key (`renew_same_key: false`: every
  binding made before the setting existed, so devices that rekey on renewal keep working, or one
  an admin set so) takes the old key or a new one, with the binding's password as the only proof. An admin
  changes it on a binding at any time (`PATCH …/est/bindings/{id} {renew_same_key}`, audited as
  `ca.est.edit`; `roll secrets cas est set NAME ID --same-key|--allow-new-key`; the switch on the
  binding's row): its next reenroll follows it. A certificate issued before roll kept keys has none
  to compare, so a same-key binding doesn't renew it (403: enrol it again); certificates live 30
  days unless the CA's `max_days` says otherwise, so that passes with them.
- **A renewal ends what it renews**, in the write that issues the
  new certificate: the old one is marked renewed (a second reenroll of it is refused, 403) and
  revoked, `superseded`, as EJBCA does (its CRL and OCSP say so at once on that node, within a
  minute on others). A device's certificates are one lineage with one live certificate: a leaked
  password renews it, but never into a pile of valid ones, and the device whose certificate was
  taken over finds it revoked and is noticed. The device switches to the new certificate as it
  gets the answer; one whose answer was lost keeps a revoked certificate and enrols again
  (`simpleenroll`, one use; with a new code once its one-time code is spent). A binding takes at most 100 reenrolls an hour (429 with `Retry-After`
  after), so a loop can't grow the CA's CRL without bound. Audited as `ca.est.reenroll`, naming the
  certificate it renews and revoked.
- **The CA's cap.** A CA keeps at most 10,000 unrevoked certificates from CSRs (`…/sign`, ACME,
  EST) valid at once; revoked ones don't count, so renewals that revoke can't stop every team's
  signing on the CA.
- **What isn't served.** `csrattrs` is a 404, which RFC 7030 §4.5.2 allows: roll asks for no
  attribute (it reads only the key and names). `serverkeygen` isn't served: a key roll made would
  cross the CDN in the clear, and few devices take one encrypted to a key of their own.
- **Wire formats** are the RFC's: a request is a PKCS#10 CSR, base64 (`application/pkcs10`; PEM is
  taken too), 64 KiB at most; an answer is a certs-only CMS SignedData, base64
  (`application/pkcs7-mime; smime-type=certs-only`, `Content-Transfer-Encoding: base64`), with the
  issued certificate alone, or for `cacerts` the CA's certificate and every one above it (and while
  a rekeyed root's old one lasts, the old root and both cross-signed certificates: RFC 7030
  §4.1.3's rollover). Errors are plain text and never hold a password. Every answer is `no-store`.
- The routes are outside the gate (`/v1/secrets/est` and `/.well-known/est` are public in rolld's
  auth rules, as ACME is), at both bases: `cacerts` (GET, no credential), `simpleenroll` and
  `simplereenroll` (POST, HTTP Basic). The project's own routes (`…/cas/{id}/est`) are in the HTTP
  table.

A device's run is in [the platforms guide](secrets/platforms.md#devices-on-a-private-network-est).

### Publicly trusted certificates

A project's own CAs are for its own clients. Endpoints that browsers and other people reach need a
certificate from a public CA, so roll is also an ACME client, as Vault 2.0's PKI External CA and
Infisical are. It gets certificates from Let's Encrypt, ZeroSSL or Google Trust Services, proves
the names with dns-01, renews them, and keys link to the result.
- **The ACME client is the edge's.** roll apps' edge already orders its own certificates and custom
  domains' certificates from Let's Encrypt (`roll_edge::acme`). roll secrets orders through the same
  code (`roll_edge::acme::order`). The only difference is the HTTP client: rolld's guarded one
  (public addresses only, no redirects, no proxy, at most 1 MiB per answer).
  roll has no DNS product of its own, so names are proven through the project's DNS provider:
  Cloudflare, Amazon Route 53, or any server that takes RFC 2136 updates signed with TSIG (BIND,
  Knot, PowerDNS, Windows DNS).
- `POST …/public-certs {name, directory_url, domains, dns_provider: "cloudflare" | "route53" |
  "rfc2136", dns_credential? | aws_role?, rfc2136?, eab_kid?, eab_hmac_key?, rotate_days?}` (admin;
  `roll secrets public-certs add NAME --domain … --dns cloudflare|route53|rfc2136`, the credential
  on stdin, or the dashboard's Keys & certificates). `directory_url` is one of
  Let's Encrypt's (`https://acme-v02.api.letsencrypt.org/directory`, staging
  `https://acme-staging-v02.api.letsencrypt.org/directory`), ZeroSSL's
  (`https://acme.zerossl.com/v2/DV90`) or Google Trust Services' (`https://dv.acme-v02.api.pki.goog/directory`,
  test `https://dv.acme-v02.test-api.pki.goog/directory`). The operator allows others with
  `ROLL_SECRETS_ACME_ALLOW` (comma-separated HTTPS directory URLs).
  - `domains` are DNS names (1 to 100), including wildcards (`*.example.com`) because dns-01 can
    prove them. A provider that couldn't prove a wildcard would refuse one.
  - For Cloudflare, `dns_credential` is an API token with Zone DNS edit on the names' zones. It's
    checked before it's kept: the token must see a zone for every name, or the request is a 400
    naming the name.
  - For Route 53, `aws_role` names one of the project's AWS roles (`…/aws-roles`, "AWS"), and no key
    is kept: each check and each order takes a 15-minute session of it, through roll's issuer or its
    ExternalId as the role trusts roll, and only while the role's maker may still manage the project.
    Without one, `dns_credential` is an access key, `ACCESS_KEY_ID:SECRET_ACCESS_KEY`, sealed as
    Cloudflare's token is. Either way it's checked as Cloudflare's is: a public hosted zone for every
    name, whose `_acme-challenge` TXT set it can read. The role or the key needs this much, on the
    names' zones:

    ```json
    { "Version": "2012-10-17", "Statement": [
      { "Effect": "Allow", "Action": ["route53:ChangeResourceRecordSets", "route53:ListResourceRecordSets"], "Resource": "arn:aws:route53:::hostedzone/Z0123456789ABCDEFGHIJ" },
      { "Effect": "Allow", "Action": ["route53:ListHostedZonesByName", "route53:GetChange"], "Resource": "*" } ] }
    ```

    (`route53:ChangeResourceRecordSets` can be narrowed further with the
    `route53:ChangeResourceRecordSetsNormalizedRecordNames` condition to `_acme-challenge.*` names.)
    roll calls `https://route53.amazonaws.com` only, signed with SigV4, through its guarded client
    (public addresses, no redirects, at most 1 MiB per answer). It finds each name's public hosted
    zone with `ListHostedZonesByName` (a private zone of the same name is skipped), reads the
    `_acme-challenge` TXT record set (`ListResourceRecordSets`), and UPSERTs it with roll's value
    added. Other values of the set are kept: another ACME client's (cert-manager, Caddy), another
    certificate's whose names overlap (`*.example.com` and `example.com` share one set), and the
    other name of a wildcard and its apex. It waits for each change to be `INSYNC` (`GetChange`,
    3 minutes at most) before the propagation wait. After the order it takes out only its own values
    (an UPSERT of the rest), and DELETEs the set only when nothing else is left, as it stands (a set
    that moved in between is read again and tried once more). Route 53 has no compare-and-swap, so
    two writers of one set can drop each other's value. roll's own orders never do: an order holds
    its `_acme-challenge` record sets in the shared database (`public_cert_dns_claims`, by hosted
    zone id and name, taken once the order has claimed its registration and found each name's zone,
    and released after its cleanup), across projects and nodes, and another order of a held set
    waits for the next pass. A set is one zone's: anyone can make a public hosted zone named
    `example.com` in their own AWS account, and its set of `_acme-challenge.example.com` is another
    set, so an order there never holds up an order in the zone the name is delegated to. An order
    held for over an hour (by orders of the same names in the same zone) is the registration's
    problem: `failing`, with `last_error` saying so, `rotation.failed` on its keys, and an hour
    before it's tried again. Another client can still write the set
    from an older read, so once the changes are `INSYNC` roll reads each set back: a missing value
    is added again and waited on once more, and still missing fails the order (saying so) before
    the CA is asked to look. A role in use can't be deleted (409), and renaming it carries over.
  - For RFC 2136, `rfc2136` is `{server, zone, key_name, algorithm?}` (`--server HOST[:PORT] --zone
    ZONE --tsig-key NAME [--tsig-algorithm …]`): the server that takes the updates (the zone's
    primary, port 53 unless given), the zone every name is in (a name outside it is a 400), and the
    TSIG key's name and algorithm, `hmac-sha256` (the default) or `hmac-sha512`. `dns_credential`
    is the key's secret in base64, as `tsig-keygen` prints it, sealed as Cloudflare's token is. The
    list shows `rfc2136`, never the secret. The server is the tenant's choice, so rolld resolves it
    through its guarded resolver once per check or order and dials that address, public addresses
    only (`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE` for local development); each exchange takes at most
    10 seconds, one after another on one TCP connection to a server (opened again if the server
    closed it while idle), so a check or an order over many names costs one handshake, not one a
    name, and an answer over 16 KiB is refused. A name and its wildcard share one `_acme-challenge`
    record, probed and read once. Since the server sets how
    long each exchange takes, all of a check's exchanges share one budget of 60 seconds, and all of
    an order's DNS work (its adds, the waits, its removes) one of 3 minutes, a third of each kept
    for removing values. Past it every step fails at once: a check is a 400, and an order fails as
    the registration's problem (`failing`, `last_error` naming the server as too slow, an hour
    before it's tried again), so one tenant's slow server never holds a request for long, nor the
    node's certificate job, which goes on to the next registration. Every message is signed
    and every answer's TSIG is verified (its MAC and its time) before roll believes it; a server
    that refuses the key answers unsigned, which roll only ever takes as the error it says (`BADKEY`,
    `BADSIG`, `BADTIME`). The check reads the zone's SOA (the server must answer it as the
    zone's authority), then adds the probe TXT value `roll-check` at each name's `_acme-challenge`
    record and removes it again: only an update shows the key may update, since BIND's and Knot's
    policies are per name. A key the server refuses is a 400 and nothing is kept. A probe whose
    remove failed (or whose add's answer was lost) may stay, and the 400 says so; the value is
    always the same, so the next check of that name removes it. An order adds its value to
    each `_acme-challenge` name (other values there stay, another ACME client's included), waits
    until the server answers with them, then until each of the zone's nameservers does (its NS set
    as the server answers it, each resolved through the guarded resolver and asked unsigned, read
    only for the value), as lego's and cert-manager's propagation checks ask the zone's
    authoritative servers: in a hidden-primary setup the CA asks the secondaries, and a transfer
    behind would fail the validation and spend the CA's limit for failed validations. A
    nameserver that doesn't serve them within the budget fails the order before the CA is asked.
    It removes only its own values after, by value. The key needs to update each name's `_acme-challenge` TXT record, for BIND (a
    wildcard's is its base name's):

    ```
    key "roll-acme" { algorithm hmac-sha256; secret "<base64>"; };
    zone "example.com" { type primary; file "example.com.zone";
      update-policy { grant roll-acme name _acme-challenge.example.com. TXT; grant roll-acme name _acme-challenge.www.example.com. TXT; }; };
    ```

    Updates can't drop each other's values, but orders hold their names in
    `public_cert_dns_claims` as Route 53's do, by server and zone, so one name carries one of roll's
    challenges at a time.
  - **A role's session for a certificate is its own.** Each one is named `roll-public-cert-<id>`
    (`roll-public-cert-check` when a credential is checked), where syncs' are `roll-sync-<id>` and
    links' leases `roll-roll-secrets-…` (roll names every session: nothing a person types can make one
    start `roll-public-cert-`). It also carries an inline session policy, so it can only
    find zones, read and write `_acme-challenge` TXT records and wait on changes, whatever else the
    role allows. A role also linked into keys (`dynamic`) hands every reader of that environment
    what the role allows, Route 53 write included. Keep the role for certificates only with
    `sts:RoleSessionName` in its trust policy, added to the conditions "AWS" gives
    (`sts:AssumeRoleWithWebIdentity` for roll's issuer, `sts:AssumeRole` for an ExternalId):

    ```json
    "Condition": {
      "StringEquals": { "<issuer host>:aud": "sts.amazonaws.com", "<issuer host>:sub": "roll-secrets:<project>" },
      "StringLike": { "sts:RoleSessionName": "roll-public-cert-*" } }
    ```

    roll checks a role when it's added, or given a new ARN or trust, as `roll-check`. Refused under
    that name, it checks it again as `roll-public-cert-check` (its probe of a made-up project too),
    so a role kept for certificates this way is added, and moved to roll's issuer, as any other.
    A refusal under both names says a `sts:RoleSessionName` condition may be the cause.

    A role shared with syncs or links can instead allow Route 53 to certificates' sessions only,
    in its permission policy: `"Condition": { "StringLike": { "aws:userid": "*:roll-public-cert-*" } }`
    on the Route 53 statements (`aws:userid` is the role's id and the session name).
  - `eab_kid` and `eab_hmac_key` (base64url) are the External Account Binding that ZeroSSL and
    Google ask for.
  - The answer is `status: "pending"`. Nothing is ordered during the request.
- **Orders run in the background.** ACME orders are slow: DNS has to spread
  (`ROLL_SECRETS_ACME_PROPAGATION_S`, 20 s unless set), then the CA checks. New orders and renewals wake
  the worker on the lease holder. It claims a due certificate in a write and orders outside
  the transaction.
  - It writes an `_acme-challenge` TXT record per name, asks the CA, takes the records down again,
    and keeps the certificate, its chain and its key sealed with the project's data key.
  - The project has one ACME account per CA. It's made on the first order (with the EAB, where
    given) and kept sealed.
  - A failed order is `status: "failing"` with `last_error` (the CA's problem, or the DNS
    provider's step and status, never a credential). It's tried again after an hour, or at once when
    the certificate is changed or renewed. A renewal that was asked for (`…/renew`, a linked key's
    rotation or leak, a change of names or DNS credential) stays asked for until an order brings it:
    tried again every hour, `failing` and in health until then.
  - Renewals asked for are counted, and an order serves only those asked before it was claimed. One
    asked while it ran (a change of names, say) is ordered next, and an order whose names changed
    meanwhile isn't kept: its certificate would name the old ones.
  - What the CA signed must name exactly the domains asked for; anything else is refused.
- **Keys link to it** as the managed link kind `public_cert` (`{kind: "public_cert", ref: "pcr_…",
  field, mode: "managed"}`, or the dashboard's Link a resource), once it's issued (before that, a
  409 `not_issued`).
  - The fields are `certificate` (`TLS_CERT`), `private_key` (`TLS_KEY`, masked), `ca_chain`
    (`TLS_CA_CHAIN`, the CA's certificates above the leaf) and `fullchain` (`TLS_FULLCHAIN`, the leaf
    then the chain, as nginx and HAProxy take it).
  - Every key and environment linked to one registration gets the same certificate, private key
    included. Linked into a protected environment and, with its private key, into one that isn't,
    the protected environment's key is readable there: health lists it as `exposed`, and a link
    that would do it (either way round) is a 409 `confirm_required` unless the change sends
    `confirm: "pcr_…"` (a batch's or a key's `PUT`; the dashboard's "Link anyway"). Give each
    protected environment a registration of its own instead.
  - **Who links it:** `reveal` and `write` on the whole project (besides `admin` on the key's
    folder, as every link), as a CA's link takes: its private key is the one every linked
    environment serves, production's names in every browser, so an admin of `staging` alone never
    reads production's key through a link of their own. A `confirm` is a speed bump, never a
    permission: it doesn't stand in for these. A change to a key that keeps such a link asks the
    same, and every issue through it (a renewal's roll to the key) asks it again of whoever wrote
    the link (`linked_by`), as they are now: a refused one stays on Health (`rotation_failing`).
  - Each key's `expires_at` is the certificate's end, so health's `expiring` and `expired` see it.
- **Renewal is the registration's.** It renews `rotate_days` after a certificate was issued: by
  default two thirds of the certificate's lifetime (60 days of Let's Encrypt's 90). It's never later
  than the lifetime less 14 days, or half the lifetime below 28 days, which is the rule SaaS keys
  follow. A `rotate_days` over that is a 400 once a certificate's lifetime is known; before the
  first certificate it's taken as at most that. A link can't set `rotate_days` or `rotate_window`
  of its own.
  - Once the new certificate is in, every linked key rotates to it through the managed-link path:
    a new version, `rotation.succeeded` on the events feed, and syncs pushing it on, a certificate
    sync to ACM, Key Vault or Cloudflare included ("Getting certificates where TLS terminates"). A key a node didn't
    reach (it stopped halfway) is rotated on the next pass.
  - The pass looks only at registrations whose keys may be behind: a certificate newer than the one
    every key was last rolled to (`rolled_serial`), a key linked in the last 2 minutes (it may have
    taken the certificate before a renewal), or every 15 minutes anyway. It reads that project's
    keys, and one node at a time rolls them (a hold on `rolled_at`). A server without an issued
    certificate reads no key at all.
  - A renewal that fails is `rotation.failed` on every linked key, and health's `rotation_failing`,
    until one works. The certificate in use keeps working until it ends.
  - `POST …/public-certs/{id}/renew` (`write`; `secrets_renew_public_cert` over MCP) and a linked
    key's rotation (`POST …/secrets/{KEY}/rotate`) ask for a new certificate now. They answer at
    once (202, or `warnings` on the key's rotation), and the key changes when the job has the
    certificate.
  - **Renewals asked for are capped**, per registration: one an hour and three a week, a 429
    `rate_limited` saying when the next may come. Each renewal spends the CA's limit for the exact
    set of names (Let's Encrypt issues 5 a week, across every account, and revoking doesn't give
    one back), so a script or an agent retrying in a loop could otherwise use it up and leave the
    names with only revoked certificates. A leak's renewal (below) counts toward the same caps: the
    week's first comes at once whatever was asked before it (a leaked key must be replaced), and
    later ones are held like any other. A held leak revokes nothing: its `secret.leaked` event says
    `rotating: false` with `reason: "already rotated"` and when the next may come (audited), so a
    writer who reveals each new key and reports it again can't spend the limit. An admin's
    `…/revoke` is never held, but counts. Scheduled renewals and new domains or credentials aren't
    counted.
- **A leaked private key is revoked at the CA, then replaced.** A leak of a key linked to a public
  certificate (roll code's landing check, `POST …/leaks` with `leaked: true` by someone who may
  write there, under `leaks.rotate = managed`) rotates it as any managed key's leak does, claimed
  once. For a public certificate that rotation first revokes the certificate the key holds at the
  CA, through the project's ACME account, with reason `keyCompromise` (Let's Encrypt then also
  refuses that key for later certificates; a CA that takes `keyCompromise` only when the
  certificate's own key signs gets `unspecified`), and then asks for a new certificate. A
  compromised key is worse than a short gap: every environment linked to it serves a revoked
  certificate until the new one is in, within minutes.
  - The `secret.leaked` event says `revoking: [serial]`, and the linked keys' `rotation.succeeded`,
    once they move to the new certificate, says `revoked: <serial>`.
  - The revocation is sent only for a reporter who may `reveal` the key in every environment that
    links the certificate, and for roll code's own finds: a key other environments serve is
    otherwise taken back from them by whoever can read one copy. Otherwise it's **held**: the key
    is still renewed, the revocation waits for an admin (`held` in the list, health's
    `revoke_failing` saying an admin revokes it), and their `…/revoke` sends it.
  - Revocation runs outside any write. One the CA doesn't take is `rotation.failed` (`via: leak`),
    stays pending, and the job asks again every 5 minutes (health's `revoke_failing` on the
    registration meanwhile); the new certificate is ordered either way.
  - The certificate a renewal replaces stays sealed on the registration (`previous_serial` in the
    list) until it ends, so a leak noticed after a renewal can still be revoked.
  - `POST …/public-certs/{id}/revoke {serial?: "current" | "previous", reason?}` (admin, audited)
    revokes by hand: `current` (the default) also orders its replacement at once (as a leak's
    renewal), `previous` the one the last renewal replaced. `reason` is `unspecified` (the
    default), `keyCompromise`, `affiliationChanged`, `superseded` or `cessationOfOperation`.
    Revoking one already revoked is a no-op; a CA that refuses is a 502 and stays pending (retried).
    Not an MCP tool: taking a certificate back for good is a person's call.
  - The list shows each revocation of a certificate that hasn't ended (`revocations`: serial,
    reason, `revoked`, `pending` with `last_error`, or `held` (a leak's, for an admin) with why).
- `PATCH …/public-certs/{id} {name?, domains?, dns_credential?, aws_role?, rfc2136?, rotate_days?}`
  (admin; `roll secrets public-certs set NAME`, `--credential` reading stdin). New domains or a new
  credential (for Route 53, a key or a role in place of the other; for RFC 2136, a new secret, or
  a new `rfc2136` with the secret it has) are checked as adding them is,
  then order a new certificate at once. A new `dns_credential` or `aws_role` makes the caller the
  registration's maker, so orders act at the replacer's
  rights from then on (the audit row names both); a name, domains or `rotate_days` change keeps the
  maker. A workload identity's login can't replace it (400: a registration's credential is replaced
  by a person, a token or the operator), as for SaaS and outside rotators. The CA and the
  DNS provider never change in place: a new one is another registration. `DELETE` is refused while a
  key links to it, and while a leak's revocation of one of its certificates is held for an admin
  (409 `in_use`, naming the serial): only `…/revoke` on the registration sends a held one, so
  deleting it first would leave a leaked, publicly trusted certificate valid at the CA. Send it,
  then delete. Its certificates stay valid until they end; a revocation the CA hasn't taken yet
  (`pending`) is still retried after the delete.
- **Never answered or logged:** the DNS credential, the EAB key, the account's key and the
  certificate's private key. The list shows the CA, names, the DNS provider (and Route 53's
  `aws_role` or RFC 2136's `rfc2136`), status, serial and dates, and the renewal caps: `renewals_asked` in the last 7 days
  (of 3) and, while the caps hold one asked for now, `renew_after`. The dashboard's panel and
  `roll secrets public-certs ls` and `show` show them. The private key
  reaches people only through a linked key's own reveal routes, and the audit log names the
  registration, the serial and the end (`public_cert.add`, `.update`, `.renew`, `.issued`,
  `.failed`, `.revoke`, `.revoked`, `.revoke_failed`, `.delete`).
- Ordering acts for whoever registered it, as they are now: a registration made by someone who may no
  longer manage the project stops ordering (`last_error` says so) until an admin registers it again.
- Checked with Pebble, Let's Encrypt's test CA, and its DNS server, through the edge's own Cloudflare
  stand-in (`crates/rolld/tests/secrets.rs`, `pnpm test:secrets --docker`). The certificate chains to
  Pebble's root, a renewal replaces it, and a name the DNS records don't prove fails as
  `rotation.failed`.
- From the CLI: `roll secrets public-certs ls | add | show | set | renew | revoke [--previous]
  [--reason R] | rm`, by name or id. Credentials (the DNS provider's, the EAB HMAC key) come on
  stdin, asked for without echo on a terminal, never as arguments.
- Not yet: other DNS providers, and ACME Renewal Information (RFC 9773).

### SSH certificates

A project's own SSH CA, as Vault's SSH engine signs them: short-lived user certificates instead of
long-lived public keys on every server. Servers trust one CA key (`TrustedUserCAKeys`).

- `POST …/ssh-cas {name, principals, max_hours?, host_domains?, max_host_days?, environments?}` (admin; `roll secrets ssh-cas add NAME --principal
  deploy`, the Keys & certificates tab) makes an Ed25519 key, sealed with the project's data key and bound to
  the CA. Its public key (`ssh-ed25519 …`, `roll secrets ssh-cas key NAME`) is what servers trust.
  `principals` are the logins it signs for; `max_hours` (24 by default, a week at most) is the longest
  a certificate lives.
- The link kind `ssh` has `certificate` (the `…-cert.pub` line) and `private_key` (an unencrypted
  OpenSSH key), one credential, with the logins in `options.principals` (the Link dialog asks); a
  login the CA doesn't allow is refused when it's linked. Each lease gets a new Ed25519 key and a
  user certificate (`permit-pty`, `permit-port-forwarding`; the key id names the lease) for its TTL
  plus five minutes, at most `max_hours`. Links are `dynamic` only: a certificate lives hours, and a
  managed rotation counts in days. Critical options narrow it, as Vault's SSH roles' do:
  `options.source_address` (the addresses it logs in from, CIDRs, a list or comma-separated; 32 at
  most) and `options.force_command` (the one command it runs). sshd refuses a certificate whose
  options it can't honour; an address that isn't one is refused when it's linked. A CA can insist
  on them, as Vault's `default_critical_options` and `allowed_critical_options` do together: its own
  `source_address` and `force_command` (`--source-address`, `--force-command` on `ssh-cas add`) go
  on every user certificate it signs. A link or `sign-user` without them gets the CA's; its own
  `source_address` must lie within the CA's (each a network inside one of them), and its
  `force_command` must be the CA's own; anything else is refused (400) when it's linked or signed,
  so a CA made for CI never signs a login from anywhere or for a shell.
- **Who links it:** linking an SSH CA takes what `sign-user` takes, `reveal` and `write` on the whole
  project (besides `admin` on the key's folder, as every link), since every resolve of the link is a login as its principals (`root`, `deploy`) on each
  server that trusts the CA, production's too. An admin who wants a CA linked by one environment's
  writers lists it in `environments` (`--environment development`): the CA then links only there
  (another environment is a 400), by whoever may reveal and write that environment (and, as every
  link, administer the key's folder), so a CA made
  for production never issues in development. A change to a key that keeps such a link (its
  comment, its tags) asks the same, since the row's writer vouches for the link, and each issue
  asks it again of whoever wrote the link, as they are now (`maker_reaches`). Code nobody vetted
  (a check, a sandbox, a fork's preview) never gets a dynamic credential, so never a certificate.
- The certificate and key formats are OpenSSH's (`PROTOCOL.certkeys`, `PROTOCOL.key`), written by roll
  and checked against OpenSSH 10: `ssh-keygen -L` reads them, and `sshd` with `TrustedUserCAKeys`
  takes the certificate for its principal and nobody else's. A certificate can't be taken back, so
  lifetimes stay short; an SSH CA a key links to can't be deleted.
- **`roll ssh -e production -- deploy@host`** (as `vault ssh` and `tsh ssh`): resolves the
  environment's `SSH_CERT` and `SSH_KEY` (`--cert`, `--identity` for other keys; a dynamic link gets
  a pair for this session), writes them to a private temporary directory (0700, the key 0600), runs
  `ssh -i … -o CertificateFile=… -o IdentitiesOnly=yes` with the rest of the arguments, deletes both
  when it exits, and exits as ssh did. It deletes them too when roll is ended first: from before the
  key is written, a Ctrl-C (while it's still being read, before ssh has the terminal), SIGTERM or
  SIGHUP (a closed terminal) removes the directory and ends roll by the same signal; once ssh
  runs, SIGTERM and SIGHUP are passed on to it (a Ctrl-C from the terminal reaches ssh itself), and
  the directory goes when ssh exits. On Windows, Ctrl-C and Ctrl-Break before ssh starts, and
  closing the console, logging off or shutting down while it runs, do the same. A person never handles the key. Hosts the project's
  SSH CAs sign are trusted by their CA (their `@cert-authority` lines are added after the user's own
  `known_hosts`, which keeps any host the user accepts), so there's no "trust this host?" on first
  use. `--key` and `sign-user` read only a public key line: given a private key's path they read
  `<path>.pub`, and anything else is refused before it leaves the machine.
- **A key you already have** (in an agent, on a hardware token): `POST …/ssh-cas/{id}/sign-user
  {public_key, principals, ttl_minutes?, source_address?, force_command?}` (`reveal`, as resolving an SSH link is, since a certificate
  is a login, and `write`, both on the whole project, as linking the CA asks;
  audited, and refused if the audit row can't be written; `roll secrets ssh-cas sign-user NAME ~/.ssh/id_ed25519.pub --principal
  deploy`, `--source-address 10.0.0.0/8` and `--force-command …` for the critical options) certifies its public key for logins the CA allows, 60 minutes by default and the CA's
  `max_hours` at most; only the public key comes to roll. `roll ssh --key ~/.ssh/id_ed25519.pub
  --ca ops --principal deploy -- deploy@host` does it per session (the private file next to it,
  or else the agent's matching key). Checked with OpenSSH 10: an RSA key held only in `ssh-agent`
  logged in to a real `sshd` as `deploy` with roll's certificate, and not as `root`.
- **Host certificates**, as Vault's SSH engine signs host keys: an SSH CA with `host_domains`
  (`--host-domain svc.internal`, a domain of the project's own: a top-level or common public
suffix such as `com`, `co.uk` or `github.io` is refused (from a built-in list of the common ones, not the whole Public Suffix List: signing hosts is an admin's, and a CA's `@cert-authority` line only reaches clients that add it); `max_host_days`, 90 by default, 397 at most) signs a server's own
  public key for its names. `POST …/ssh-cas/{id}/sign-host {public_key, hosts, days?}` (admin, since
  a host certificate lets a server stand in for those names; audited; `roll secrets ssh-cas
  sign-host NAME /etc/ssh/ssh_host_ed25519_key.pub --host db1.svc.internal`) takes the key line
  (Ed25519, ECDSA P-256/384/521, or RSA of 2048–16384 bits, parsed with bounds), checks each name is
  under a host domain (a `*.` one level under one too), and answers the `…-cert-v01@openssh.com`
  line for sshd's `HostCertificate` and the `known_hosts` line clients add: `@cert-authority
  *.svc.internal,svc.internal ssh-ed25519 …` (`roll secrets ssh-cas known-hosts NAME`, the CA's row
  in the Keys & certificates tab). The server's key never leaves it. A CA may sign users, hosts or both.
  Checked against OpenSSH 10: `ssh-keygen -L` reads all three key types' certificates as host
  certificates, and `ssh -o StrictHostKeyChecking=yes` with only the `@cert-authority` line accepts
  a real `sshd`'s Ed25519, ECDSA and RSA host certificates and refuses another name (`Host key
  verification failed`).
### Sensitive keys
A key tagged `sensitive` (`roll secrets set KEY --tag sensitive`, or its tags in the dashboard) can be
written but never read back by a person or a token, as Vercel's sensitive environment variables and
Doppler's restricted secrets: only roll apps' builds and instances get its value (`ForApps`
resolves as a runtime), where the service's code uses it. An untrusted ephemeral environment is
read without it by everyone, roll apps included: a fork's preview deployed on roll apps doesn't get
it, and leaves out dynamic keys and what doesn't resolve instead of failing the deploy.
- Everything else is a person or acts for one, so it's withheld there. The operator is no exception.
  - `…/values` and `roll run` leave it out and name it in `withheld`, so `roll run` still starts,
    saying so. `…/secrets/{key}/value` answers 403, and so does every version of a key that's
    sensitive now: tagging a key keeps its value, so an older version holds it too.
  - A reference doesn't resolve to it (`${KEY}` can't carry it into another key). A change
    request's values hide it, when it's sensitive now or the request makes it so (a promote, a new
    key). A backup carries its name, not its value.
  - Checks, sandboxes (a terminal), previews, syncs (a target its maker chose and may read back:
    the key is "not synced" and the target keeps what it had; a certificate sync whose credential a
    sensitive key holds is refused, a forced `…/run` too) and CI's workload identities don't
    get it.
  - Nor does another roll product's reference that a person or a token chose
    (`Secrets::bind_ref`, then `resolve_as`: search's snapshot repositories). Whoever may write
    the product's settings chooses where the value goes (their own S3 endpoint), so the key is
    refused when it's chosen, and at every read if it's tagged later. It reaches only
    operator-written storage targets (`resolve_for`, "Other roll products").
  - A product's one-off use for a person's request (`Secrets::use_once`: roll apps writing a
    domain's records) reads it only when an admin of its folder opted it in for that one use,
    with the tag `use-<product>-<use>` (`roll secrets allow-use apps.dns CF_TOKEN` tags it
    `use-apps-dns`), and only for the product's fixed host ("Other roll products"). A use is
    one host: roll apps' DigitalOcean token has its own, `apps.dnsdigitalocean`
    (`use-apps-dnsdigitalocean`), so a key opted in for Cloudflare's API is never sent to
    DigitalOcean's. A writer can't add or remove a `use-…` tag, and a promote leaves the
    target's as they are.
- Nothing tests a guess against it either: no fingerprint, weakness or typed-key misfit shows for
  it, comparing environments says `hidden`, a local file's diff skips it, and the leak scan
  (`POST …/leaks`) doesn't match it. roll code's own scans of pushed code still do: a sensitive
  value in code leaked like any other.
- Sensitive is for good: a write that takes the tag off is refused (delete the key and set it again
  for a value people can read).
- In-process callers say what they are (`Caller::runtime`): `Caller::consumer` is one, and
  `.not_runtime()` makes it not (checks and sandboxes). A runtime's read names the keys whose value
  holds a sensitive one, directly or through a reference, in `sensitive`, so it uses them and never
  shows them (roll apps puts them in a container's environment and masks them in its variables, as
  its own sealed ones).

### Plain keys
A key tagged `plain` (`roll secrets set PORT 8080 --tag plain`, or the row's "Mark as config
(plain)") is configuration, not a secret: `PORT`, `NODE_ENV`, an app's name. Doppler's unmasked
secrets ([docs](https://docs.doppler.com/docs/secret-visibility)) and Vercel's environment variables
that aren't sensitive ([docs](https://vercel.com/docs/environment-variables/sensitive-environment-variables))
draw the same line. It reuses reads' existing `plain` list, which named linked keys whose field
isn't a credential (a host, a port), so a consumer that hides values in its logs (roll apps) may show
it.
- Health never calls it `exposed` (the same value in staging and production is expected), `weak`
  or `public`, and its row shows neither "also in" nor "weak".
- A leak scan never matches it: a value meant to be in code is no leak, and doesn't block a land.
- It's still read, revealed and audited as any key is: `plain` changes what roll flags, not who may
  read it.
- A key is `plain` or `sensitive`, never both (400). Sensitive is for good, so a sensitive key never
  becomes plain, and a promote that carries `plain` onto a sensitive key drops it.

### Keys kept to their environment (no-inherit)

A key tagged `no-inherit` (`roll secrets set DB_URL … --tag no-inherit`) stays in its environment:
an environment based on this one (an ephemeral environment's base, "Ephemeral environments") doesn't
inherit it, as if the base didn't have it. roll apps keeps a service's links (`/services/<id>`) this
way, so a preview based on production never gets production's credentials through the base.
- It's left out where a read follows the base, before anything is read, issued or decrypted for it,
  so values, resolves, reveals, digests, listings, syncs and exports of the based environment all
  agree. A person's own value over the key is kept to the environment too.
- It only narrows who reads the key, so any writer may set it.
- It's for good, like `sensitive`: only deleting the key takes it off. A write or a batch that
  drops the tag is refused (400), and a promote or a product's chosen tags carry it over.
- **Imports keep their own rules:** a folder that imports this one still gets the key. An import
  is a choice made where both folders are readable (a reader never gets a key through an import
  of a folder it couldn't read), and another project's share carries only stored values, never a
  link or a reference. To keep a key out of an import, keep it out of the imported folder.
### Encryption keys
Encryption as a service, as Vault's Transit engine and Infisical's KMS give: an app sends data and
gets ciphertext back under a named key that never leaves roll, so it can keep encrypted fields (card
numbers, tokens, notes) in its own database without holding a key.
- `POST …/transit {name}` (admin; `roll secrets transit add NAME`) makes a key. Each version is 32
  random bytes sealed with the project's data key, bound to the key and version, so a project's
  customer-managed key covers it too.
- `POST …/transit/{name}/encrypt {plaintext (base64), context?}` (`write`) answers `{ciphertext}`:
  `roll:v<version>:<base64url(nonce ‖ AES-256-GCM)>`. `context` (a row's id, say) is bound in: the
  same ciphertext under another context won't open. `{items: […]}` encrypts a batch (1,000 items,
  4 MiB at most; 64 KiB each) and answers `{items: [{ciphertext}]}`.
- `…/decrypt {ciphertext, context?}` (`reveal`, audited) answers `{plaintext}` (or a batch);
  `…/datakey {context?}` (`reveal`; `roll secrets transit datakey NAME --key-file F`) a fresh
  256-bit data key and its ciphertext, for encrypting large data locally (envelope encryption).
- `…/rotate` (admin) adds a version new encryptions use; older ones keep decrypting.
  `…/rewrap` (`write`; `roll secrets transit rewrap NAME`, one ciphertext per line on stdin, sent
  in batches) re-encrypts under the newest without the plaintext leaving roll, and
  `PATCH …/transit/{name} {min_decrypt_version}` (`roll secrets transit retire NAME --min-version N`,
  the dashboard's archive button) retires older versions; a lower one brings them back.
  `DELETE …/transit/{name}?confirm=<name>` (`roll secrets transit rm NAME --confirm NAME`, the
  dashboard's delete, its name typed) deletes a key for good: what it encrypted can't be decrypted
  again.
- Every AES key also signs and computes HMACs, each with its own key derived from the version's
  bytes (HKDF-SHA256, one label per use). `…/sign {input (base64)}` (`write`) answers
  `{signature}`: `roll:v<version>:<base64url>`, Ed25519 over the input exactly as given, so a
  service holding only the public key checks it with any Ed25519 library (webhooks, tokens an app
  issues). `…/verify {input, signature}` (`read`) answers `{valid}`; `GET …/public` (`read`) is
  every version's public key as raw base64, PEM (SPKI) and a JWK (`kid` `<name>:v<version>`).
  `…/hmac {input}` (`write`) answers `{hmac}`, HMAC-SHA256, stable for one input: a lookup column
  over encrypted fields (a blind index). `…/hmac/verify {input, hmac}` (`roll secrets transit hmac-verify NAME HMAC`) answers `{valid}` and is
  `write`, not `read`: it answers guesses about the input. All take batches, as encrypt does; a
  signature or HMAC by a retired (`min_decrypt_version`) or unknown version is `valid: false`, a
  malformed one a 400.
- **RSA and ECDSA keys**, as Vault's transit has them, for JWT and JWS tooling that takes RS256,
  PS256 or ES256 but not EdDSA: `POST …/transit {name, type}` (`roll secrets transit add NAME
  --type rsa-2048`, the dashboard's Type) with `type` one of Vault's names, `aes256-gcm96` (the
  default, everything above), `rsa-2048`, `rsa-3072`, `rsa-4096` or `ecdsa-p256`. Each version is a
  private key made in roll (PKCS#8, sealed as an AES version is) that never leaves it.
  - `…/sign` and `…/verify` take Vault's options, each with Vault's default: `hash_algorithm`
    (`sha2-256`, `sha2-384` or `sha2-512`; ECDSA takes `sha2-256` only), `signature_algorithm`
    (RSA: `pss`, the default, or `pkcs1v15`) and `marshaling_algorithm` (ECDSA: `asn1`, DER, the
    default, or `jws`, `r ‖ s` as a JWS carries it). A signature is `roll:v<version>:<base64url>`
    whatever the key: with `jws` the part after the version is a JWS's signature as it stands. A
    check takes the options the signature was made with. `roll secrets transit sign NAME
    [--hash …] [--signature-algorithm …] [--marshaling …]`, and `verify` the same. An AES key's
    Ed25519 takes no options (400 with any).
  - RSA keys also encrypt, with RSA-OAEP (SHA-256, MGF1 SHA-256): `…/encrypt` answers `roll:v<n>:`
    and the OAEP ciphertext in base64url, the `context` being OAEP's label. Anyone with the public
    key can encrypt for it outside roll (that ciphertext as `roll:v<n>:<base64url>` decrypts in
    roll). OAEP takes 190 bytes at most under 2048 bits (318 and 446 under 3072 and 4096), so a
    larger plaintext is a 400 that says to encrypt a data key (`…/datakey` works on an RSA key)
    and the data with it. ECDSA keys only sign: `…/encrypt`, `…/decrypt`, `…/rewrap` and
    `…/datakey` are 400s on them, and HMACs (`…/hmac`) are an AES key's alone.
  - `GET …/public` answers each version's SPKI (`public_key`, base64 DER), its PEM and a JWK: RSA's
    `{kty: "RSA", n, e, kid}` (no `alg`, since the key signs RS256 and PS256 alike) and ECDSA's
    `{kty: "EC", crv: "P-256", x, y, kid, alg: "ES256"}`, `kid` being `<name>:v<version>` as a JWT's
    header names it.
  - Versions, rotation, `min_decrypt_version`, deletion and backups work as for AES keys. A key is
    brought from outside only as AES (a 400 for the others). Checked with ring (another
    implementation than roll's aws-lc) against the exported keys: RS256, PS512 and ES256 in both
    encodings verify, and OAEP made with the `rsa` crate opens in roll.
- **Batches answer per item.** `{items: […]}` answers 200 with one entry per item, in order:
  `{ciphertext}` (or `plaintext`, `signature`, `valid`, `hmac`), or `{error}` for an item that
  failed (a ciphertext that doesn't open under this key and context, a retired version, input
  that isn't base64), so a migration rewrapping a table skips the rows that don't open rather than
  losing the batch. An `error` says why in roll's words, never an input, a plaintext or a key. A
  batch's decrypt is audited with how many failed ("decrypted 2 of 3 ciphertexts with cards; 1
  failed"), and so is a rewrap with failures. The single-item form keeps its 400, and a batch
  past the limits, a key the caller can't reach or no such key fails the whole call.
- **One key, not the project.** Signing is `write`, as encrypting is, and every call on a key
  (`…/encrypt`, `…/decrypt`, `…/sign`, `…/rotate`, `PATCH`, `DELETE`…) asks for the action on that
  key: a grant can be narrowed to one key with the rule's `index`, `{"id": "prj_x", "index":
  "payments"}` (docs/permissions.md). A rule on the whole project reaches every key. Making a key
  stays the project's (`admin` on it), and the list shows a one-key grant only the keys it names.
- A key can be brought from outside, as Vault's and Infisical's KMS imports: `POST …/transit {name,
  key, vault_version?}` or `…/rotate {key, vault_version?}` (admin and reveal on the key; `roll
  secrets transit import NAME [--vault-version N]` with the key on stdin) takes 32 bytes (base64) as
  the first or newest version. Bringing a key is reveal: whoever knows a version computes everything
  encrypted, signed or HMACed under it from then on, with no decrypt to audit. So `…/rotate {key}`
  takes a key only into one whose versions were all brought (409 once roll has made one: bring a key
  as a new key), as Vault and AWS KMS import only into imported keys.
  From Vault's transit (an exportable `aes256-gcm96` key, `vault read
  transit/export/encryption-key/NAME/<n>`), name each version's Vault number: Vault's own
  ciphertexts, `vault:v<n>:…`, then decrypt under it (Vault's AAD is empty, so no context; derived
  keys aren't brought over) and `…/rewrap` moves them to `roll:v…`, so data encrypted before roll
  comes over without its plaintext leaving. Checked against Vault 1.20: its exported key brought in,
  its `vault:v1:` and `vault:v2:` ciphertexts decrypted and rewrapped. The listing marks brought
  versions (`imported`, `vault_version`); backups keep the Vault numbers.
- A failed decrypt or rewrap is audited too (probing contexts leaves a trace). A backup carries every
  key's versions, in the archive sealed to its taker's key, so a restore (here or on another server)
  still opens what they encrypted; ciphertexts are bound to their context, not to the key's id.
- Nonces are random (96-bit): rotate a key well before 2³² encryptions under one version, the bound
  AES-GCM sets for random nonces (`…/rotate`, then `…/rewrap` what matters), or on a schedule:
- **`auto_rotate_period`**, as Vault's: `POST …/transit {name, auto_rotate_period}` or `PATCH
  …/transit/{name} {auto_rotate_period}` (admin, audited; `roll secrets transit add NAME
  --auto-rotate 30d`, `roll secrets transit auto-rotate NAME 30d|off`) takes seconds or a duration
  (`90m`, `24h`, `30d`; `s`, `m`, `h`, `d`), 0 to rotate only by hand. It's an hour at least, Vault's
  minimum; Vault sets no maximum, and roll's is a century, which keeps every date in range. A key
  is due a period after its newest version (a hand rotation moves the schedule on too), and the
  listing has `auto_rotate_period` (seconds) and `next_rotation`. The sweeper rotates every due key
  once: it claims the key in a write (another node's claim holds for ten minutes, the most an
  RSA-4096 version takes), makes the version outside any write, then adds it in a second write only
  if nothing rotated the key meanwhile, audited as `roll:transit-auto-rotate` ("rotated encryption
  key tokens on its schedule (every 1 day), version 2"). Older versions keep decrypting and
  verifying as after a hand rotation; `min_decrypt_version` still retires them. A scheduled
  rotation that fails (the project is being deleted, the customer's key refuses, a damaged
  version) is tried again an hour later, doubling, never later than the period, and the key is on
  Health as `rotation_failing` (`key` its name, `environment` empty, the detail why and when it's
  tried again) until a rotation works, by the schedule or by hand.

## Consumption

### `roll secrets` and `roll run`

```
roll secrets ls      [-p project] [-e env] [--path /]          # subfolders, then keys (masked), comments, tags, your overrides
roll secrets get     KEY [--raw]
roll secrets totp    KEY [--wait]                               # a TOTP key's current code and the seconds left
roll secrets totp verify KEY                                    # check a code from stdin (write on the key); exits 1 unless it's valid
roll secrets set     KEY=VALUE… | KEY (value from stdin: asked for without echo on a terminal, one line) [--comment] [--tag]
roll secrets rm      KEY…
roll secrets allow-use apps.dns KEY… [--off]                   # a sensitive key for one of roll's uses (the folder's admin only): apps.dns (Cloudflare), apps.dnsdigitalocean
roll secrets import  .env [--overwrite]                         # one change (.env or JSON)
roll secrets edit                                               # the folder in $EDITOR, one change
roll secrets set     KEY --generate 48                          # a random value made locally
roll secrets set     KEY=VALUE --personal                       # your own override, read wherever you're signed in as yourself (roll login); not with a ROLL_TOKEN
roll secrets health  [--fail-on critical|serious|warning|never]  # every finding, every environment, worst first; fails on open ones at serious or worse
roll secrets dismiss ISSUE KEY -e ENV [--path /] --reason revoked|false_positive|used_in_tests|wont_fix [--comment …] | --reopen   # a finding that isn't to fix
roll secrets bind    KEY --host api.stripe.com… [--header 'Authorization: Bearer {}' | --query NAME] [--untrusted]   # for placeholders; unbind KEY takes it off
roll secrets setup   [-p P -e ENV --path /] | --approve | --show | --clear   # this directory's project (alone: approve roll.toml's, or pick)
roll secrets doctor                                            # this machine's setup, checked
roll secrets check   [.env.example] [--strict]                # keys a template names that the environment lacks
roll secrets scan    [PATH…] | --staged [--allow-unstored]    # this project's values and credentials it doesn't hold: where, never what
roll secrets scan    --store [KEY=]FILE:LINE                   # move one such credential in; prints what to write instead
roll secrets scan    --pre-receive [--budget 4s] [--fail-open] [--breakglass-unrecorded]  # a git server's hook: refuse a push that adds a value (a scan-only token is enough)
roll secrets breakglass [off | LOGIN[@token:ID]… | token:ID… | *]  # who may push past the hook with `git push -o breakglass` (default: no one; a login is bound to the hook's token)
roll secrets render  config.tpl [--out config.yml [--watch --exec CMD]]   # ${KEY} filled in
roll secrets export  [--format dotenv|json|shell|yaml|docker|kubernetes] [--name N --namespace NS] [--allow NAME]…
roll secrets mount   .env [--format dotenv|json] [--allow NAME] # a named pipe each read of which gets the current values ("A local .env")
roll secrets envs    ls | add NAME [--base ENV --ephemeral] | rename OLD NEW | rm NAME [--yes] | recover NAME | order A B C
roll secrets history [KEY]   roll secrets rollback --to SEQ | --at TIME
roll secrets diff    --from development --to staging [--all] | --file .env   # two environments (--all: matching keys too; a sensitive key is "(sensitive)", never compared), or a local copy
roll secrets promote --from development --to staging [KEY… | --all] [--dry-run | --yes]   # lists what it adds and overwrites, then asks
roll secrets audit   [--key KEY] [--format csv|jsonl] | verify [--since TIME] [--file F --jwks F [--allow-unsigned-tail]]
roll secrets events  [--kinds K,…] [--env ENV] [--after SEQ] [--follow]   # the events feed ("Events")
roll secrets syncs   ls | add KIND --target name=value… | run ID | rm ID
roll secrets sinks   ls | add URL [--from-start] [--format splunk|datadog|bearer] (token on stdin) | rm ID | test ID | pause ID | resume ID
roll secrets purge   KEY [--before N] [--yes]   roll secrets retention 365|forever [--yes]   # say what they destroy, then ask for the environment's (purge) or project's (a shorter retention) name; refused off a terminal without --yes
roll secrets leaks   [managed|off]           # leaks.rotate ("When a value leaks"); no argument shows it
roll secrets insights [--unused]             roll secrets shares [--revoke ID]
roll secrets leases  [--renew ID | --revoke ID]
roll secrets databases ls | add NAME [--role A --role B] [--group G] [--ca FILE] (admin URL on stdin) | rm ID
roll secrets directories ls | add NAME --url URL --bind-dn DN [--flavor F] [--account DN…] [--user-base-dn DN] [--group DN…] [--ca FILE] (bind password on stdin) | rm ID
roll secrets snowflake ls | add NAME --account A [--privatelink] --admin-user U [--admin-role R] --key FILE|- [--auth password] [--user U] [--role R…] | rm ID
roll secrets atlas   ls | add NAME --group-id ID --client-id ID [--user A --user B] [--role role@db…] (client secret on stdin) | rm ID
roll secrets aws-users ls | add NAME USER --role ROLE | rm ID
roll secrets clouds  ls | add-gcp NAME --audience A --service-account SA | add-azure NAME --tenant T --client-id C [--scope S] | rm ID
roll secrets issuer rotate [--now --retire KID]   # the operator's: the next key now; --now --retire pulls a leaked one
roll secrets policy get | set [--production-approvals N] [--leaks-managed] [--sync-kinds K,…] [--no-stored-cloud-keys] [--max-token-days D]   # the operator's ("Guardrails"); get lists every exception too, set replaces it
roll secrets kubernetes-clusters ls | add NAME API_URL --namespace NS… [--cluster-wide] [--ca FILE] (admin token on stdin) | set ID [--namespace NS…] [--cluster-wide true|false] | rm ID
roll secrets cas     ls | add NAME --domain D… [--allow-ip] [--max-days N] | cert ID | sign ID [CSR|-] [--days N] [--chain]
roll secrets cas     renew ID [--rekey] [--days N]                                 # a root's new certificate (same key, or a new one cross-signed)
                     | certs ID | revoke ID SERIAL | rm ID
                     | acme eab add ID [--name D…] [--days N] [--label L] | acme eab ls ID | acme eab rm ID EAB
                     | acme pre-authorize ID on|off                       (`ca` is the same command)
roll secrets ssh-cas ls | add NAME [--principal P…] [--max-hours N] [--host-domain D…] [--max-host-days N] | key ID
                     | sign-host ID [KEY.pub|-] --host H… [--days N] | known-hosts ID
                     | sign-user ID KEY.pub --principal P… [--ttl-minutes N] | rm ID
roll secrets transit ls | add NAME [--type rsa-2048|ecdsa-p256…] [--auto-rotate 30d] | rotate NAME | auto-rotate NAME 30d|off | encrypt NAME [--context C] | decrypt NAME [--context C] | rm NAME --confirm NAME
roll secrets transit sign NAME | verify NAME SIGNATURE [--hash H] [--signature-algorithm pss|pkcs1v15] [--marshaling asn1|jws] | hmac NAME | public NAME   # stdin is the input
roll secrets transit import NAME [--vault-version N]                                # the key on stdin
roll secrets kubernetes [--name N] [--namespace NS] [--refresh 1h] [--url URL]   # ESO manifests
roll secrets reach [KEY]                     # who and what can read it
roll run [-p project] [-e production] [--path /] [--env-file .env]… [--allow-unresolved] [--totp-codes] [--watch [--keep-leases]] [--mask | --no-mask] [--allow NAME]… [--fallback FILE [--fallback-max-age 7d]] -- <command…>
roll ssh [-p project] [-e production] [--cert SSH_CERT] [--identity SSH_KEY] -- <ssh arguments…>
roll completions bash|zsh|fish|powershell
```

- **Signing in.** `roll login <url>` opens the browser (or, over SSH, shows a code to enter in a
  browser elsewhere), and later commands go to that roll without `ROLL_API_URL`: with several
  logins, to the one signed in to last; `ROLL_API_URL` always wins. Its consent screen starts from
  the `developer` preset (docs/permissions.md, "Presets"), so after one Allow `roll run -p shop`
  reads every environment that isn't protected, as far as the person's role there reaches, without
  asking, as `doppler login` then `doppler run` does. A protected environment (production) asks:
  `roll run` prints where to approve it and waits, and an approval of that request lets it through
  (once, or for a while). Installing: [Getting started](secrets/getting-started.md).
- The project is `-p`/`ROLL_PROJECT` (a name or id), the environment `-e`/`ROLL_ENV`, the path
  `--path`/`ROLL_SECRETS_PATH`. Without them, `roll secrets setup -p shop -e staging [--path /api]`
  remembers them for the current directory and the ones under it, in the user's own
  `~/.config/roll/secrets.json` (never the repo), so `roll run -- npm start` needs no flags there
  (`--show`, `--clear`). A project of that name that doesn't exist is made first, through the
  workspace's `POST /v1/workspace/projects` as whoever the CLI is signed in as: after a yes in a
  terminal (`Create project "shop"? [y/N]`), or with `--create` in a script. Then the repo's
  suggestion, then `development` and `/`. A scoped token (`ROLL_TOKEN`) implies its project. In a
  terminal with no `-p`, `setup` lists the projects the login can see, then the chosen one's
  environments (protected ones marked), and remembers the pick.
- **The repo's suggestion** (Doppler's `doppler.yaml`, Infisical's `.infisical.yaml`, with
  direnv's `allow`): `[secrets]` in the nearest `roll.toml` walking up from the current directory
  may hold `project`, `environment`, `path`, and `branches`, a table of branch glob to environment
  matched against the checked-out branch with roll code's glob table (`*` within a segment, `**`
  any segments, the whole name: `release/*` matches `release/1.2`; the longest matching pattern
  wins, else `environment`). It sits beside roll code's `unstored_credentials`. Any other key, and
  anything that looks like an API URL, a token or a value, is named and ignored: a repository never
  chooses where a token goes. A pattern, a project or a path holding a control character (a
  terminal escape: one could erase the line that says `branch ** → staging` and write another) or a
  bidi control is ignored too, and everything of the file roll prints (what it suggests, what it
  ignored, the file's path) has those characters written as escapes (`\u{1b}`), so the table the
  approval shows is the table approved.
  - It's used only once the person has approved that exact table for that directory: `roll secrets
    setup` with no flags shows it and asks in a terminal, `roll secrets setup --approve` approves it
    in a script. The approval keeps the directory and a SHA-256 of the table as used in
    `secrets.json` under `approved` (`{"<dir>": {"sha256": …, "at": …, "table": {…}}}`, beside the
    directories' own setups), so a changed table asks again and says what it was. Until then every
    command prints what the repo suggests and how to approve it, and uses nothing from it.
  - A protected environment is never taken from it, even approved (a cloned repo can't route
    production values to the code it ships): `roll run` asks the environment's answer, which says
    whether it's `protected` (or `trusted` to read a protected base), and refuses, naming `-e`,
    `ROLL_ENV` and `roll secrets setup -e` instead. The check is made on every use, so a later
    `envs protect` applies at once, and an outage refuses rather than guesses. `roll run --watch`
    makes it again before each re-read: an environment that became protected while it ran stops
    the command (a check that fails keeps it running on what it had, as a failed read does).
  - Precedence, per value: flags, then the variables, then the person's own setup, then the
    approved table, then `development` and `/`. The table speaks for the project it names: given
    another project, none of it applies.
- `roll secrets doctor` checks that setup in one go, each line ok or FAIL: who the token is (and
  the project it's bound to), the directory's project, environment and folder and where each came
  from (a flag, a variable, your setup, `roll.toml` and the branch pattern, the default), whether
  the repo's table is approved (and what it left out), and how many keys it can
  read there, anything there that needs fixing now (expired, missing, exposed or in-the-browser keys, from health),
  the keys a `.env.example` names that it lacks, whether a local `.env` still matches (the diff
  above, by fingerprint), and whether staged files hold any of
  the project's values (the scan, names only). It fails when a check does: a first step when
  `roll run` doesn't see what it should.
- `roll run` never hands the command roll's own credentials: a `ROLL_*` variable named like one
  (`_TOKEN`, `_TOKEN_FILE`, `_KEY`, `_PASSWORD`, `_SECRET`, `_CREDENTIAL_FILE`: `ROLL_ADMIN_TOKEN`,
  `ROLL_TOKEN`, `ROLL_FALLBACK_KEY`…) is dropped from its environment unless the project sets
  that name itself, so an app and its dependencies never act as roll's operator or with the token
  that read its values. `--keep-roll-credentials` passes them on (a script that calls `roll`).
  Every `_URI` or `_URL` name counts too (a webhook's path or a `?token=` carries a credential), except roll's own addresses (`ROLL_API_URL`, `ROLL_WEB_URL`…) unless they carry a password. `roll apps exec` and
  `roll secrets render --exec` drop the same names.
- `roll run` never lets a value steer this machine's own programs. An environment's values are
  whoever-can-write-them's, often narrower than the person or job running the command (an agent's
  token, a CI job's workload grant, a review app, a contractor's folder rule); one
  `NODE_OPTIONS=--require=…`, `BASH_ENV` or `LD_PRELOAD` would run their code with everything the
  machine holds. So a value from roll (the environment's, or an env file's `roll://` reference)
  whose name is a loader's, a shell's, a runtime's or a tool's (`PATH`, `HOME`, `LD_*`, `DYLD_*`,
  `NODE_*`, `npm_config_*`, `GIT_*`, `PYTHON*`, `JAVA_*`, `SSH_*`, `*_OPTS`, `*_OPTIONS`,
  `*_PROXY`, `CC`, `MAKEFLAGS`, and names whose value is itself a command: `CMAKE_*`, `CCACHE_*`,
  `GOCACHEPROG`, `VIMINIT`, `MANOPT`, `RSYNC_RSH`, `DBUS_*_BUS_ADDRESS`, `FCEDIT`,
  `KUBECTL_EXTERNAL_DIFF`…; the prompts a shell expands with command substitution: bash's `PS0`
  to `PS4` and `PROMPT_COMMAND`, zsh's `PROMPT`, `PROMPT2` to `PROMPT4`, `RPROMPT`, `RPROMPT2`,
  `RPS1`, `RPS2`, `SPROMPT` and `PROMPT_EOL_MARK` under `PROMPT_SUBST`; glibc's `GLIBC_TUNABLES`;
  in any case; a few inert ones such as `NODE_ENV` and `RUST_LOG`
  are set) is left out and named on stderr (`not set here (they'd steer this machine's programs;
  --allow NAME sets one anyway): NODE_OPTIONS`), never its value. `--allow NAME` (repeatable, any
  case) sets one for that run. The shell's own variables and an env file's plain values are this
  machine's and stay. The list is `crates/roll-cli/src/steering.json`, shared with `roll apps dev`
  and the GitHub Action; GitHub's runner refuses `NODE_OPTIONS` from `GITHUB_ENV` for the same
  reason. `roll secrets render --exec` puts no value in its command's environment (they go to the
  file), and `roll secrets agent` starts no command.
- `roll secrets export --format shell` and `--format dotenv` (the default) leave out the same
  names, named on stderr, with the same `--allow NAME`: both are loaded as this machine's
  environment (`eval` in a direnv `.envrc`, direnv's `dotenv`, `set -a; . ./.env`, Node's
  `--env-file`, which applies `NODE_OPTIONS` from the file), where one `PROMPT_COMMAND` or `PATH`
  reaches every program the person runs in that shell. The CLI reads the values as JSON and writes
  those two formats itself, quoted as rolld quotes them. The other formats keep every value:
  `docker` is a container's environment (the image's programs, not this machine's), and `json`,
  `yaml` and `kubernetes` are files a program parses, which start nothing. The values route's own
  `format=shell` and `format=dotenv` still answer every value (a caller other than `roll` picks
  what to set).
- Quoting. Every `.env` roll writes (`format=dotenv`, the dashboard's `.env` download, `export`,
  `edit` and `mount`) quotes a value with one function, `roll_secrets_ref::dotenv_value` (the CSI
  provider's `format: dotenv` with its Go port, `dotenvValue` in `sdk/csi-provider`), so a
  shell sourcing the file (`set -a; . ./.env`) gets the value back and runs nothing in it:
  - a plain value (letters, digits and `-_./:@+,=%`) as it is;
  - otherwise in single quotes, line breaks included, unless it holds a `'`, a carriage return or
    `\\`, or ends with `\`;
  - otherwise in double quotes, with `\`, `"`, `$` and `` ` `` escaped by a backslash (a POSIX
    shell's rules inside double quotes), line breaks as they are and a carriage return as `\r`.

  `format=shell` is `export KEY='…'` with `'` written `'\''`. Single quotes are literal in sh,
  Node's `--env-file`, dotenv (npm), python-dotenv, direnv's `dotenv` and Compose's `env_file`, so
  those readers load the same values, with one exception: python-dotenv expands `${NAME}` in every
  quoting (`interpolate=False` turns that off). The double-quoted form is read exactly by sh,
  direnv, python-dotenv and roll's own import; Node and dotenv (npm) keep the backslashes, and
  Compose keeps the one before `` ` ``. A carriage return is read as `\r` by sh and Node. direnv
  refuses a value ending with `\`. `docker` (`--env-file`) has no quoting at all: lines are taken
  as written, and a value with a line break is refused. roll reads `.env` files with one function,
  `roll_secrets_ref::parse_dotenv` (`roll secrets import` and the paste on the server,
  `roll run --env-file`, `roll apps vars --from-file`; `roll secrets check`'s template and roll
  apps' example file through its names-only `dotenv_names`), and its rules again in
  `apps/dashboard/src/lib/dotenv.ts` (the paste's preview, roll apps' paste and raw editor, and the
  VS Code extension). Both quotes go on over several lines; inside double quotes `\\`, `\"`, `\$`
  and `` \` `` are the character, `\r` a carriage return, `\n` and `\t` (which files written before
  this quoting have) a line break and a tab, and a backslash before anything else stays. Only a
  comment may follow a closing quote, and any other value is trimmed and ends at ` #`. The cases
  are `crates/roll-secrets/src/dotenv-cases.json`, read by `roll-secrets-ref`'s, the CSI
  provider's, the dashboard's and the extension's tests.
- `roll run --watch [--interval 5]` keeps the command as a child and restarts it (SIGTERM, then
  SIGKILL after 10 s) when the environment changes. It polls `…/digest`, a hash of the folder's
  effective keys, versions, fingerprints and links, and of what their references reach (in this
  environment or another), that decrypts nothing, issues nothing and isn't audited
  (`Secrets::digest` in process). It compares from the digest each `…/values?digest=1` answer
  carries, which the server takes just before that read (asked for, since it costs about as much
  as the read): a write that lands while the command's values are
  being read (or re-read, or newly referenced) is still a change, never folded into what it
  compares against. After a change it reads only what changed (`…/values/delta`, "Delta reads"),
  merged into what it holds. The message names the folders that moved (`production:/ changed`). A change
  that doesn't resolve, or whose read fails (no answer, a 5xx), keeps the running command and is
  read again: 1 s, doubling up to `--interval`, each wait with jitter, until it arrives (what it
  compares against moves only once a read worked). A live link's resource rotated through roll
  moves the digest of every folder that links it (a password changed outside roll can't).
  - **A restart stops the whole command.** On Linux and macOS the command runs in a process group
    of its own, and the SIGTERM (then SIGKILL after 10 s, to whatever is left) goes to the group,
    so a server behind `sh -c`, `npm` or a Procfile runner stops and frees its port before the new
    one starts. Run from a terminal, the group gets the terminal's foreground, as a shell's job
    does: it reads the terminal (a dev server's shortcuts), Ctrl-C reaches it, and Ctrl-Z stops it
    and roll together (`fg` resumes both).
  - **A refused token ends it.** A 401 (the token revoked, suspended or unknown), or a 403 saying
    it was revoked or expired, from a poll, a read or a lease's renewal stops the command (its
    group) and roll exits non-zero, saying the token was refused: the process it fed doesn't
    outlive it. So does a 403 `reveal_approval_required`: where a person's reveals wait on another
    person's approval ("Approved reveals"), an approval pays for one read, so a person's watch there
    stops at the first change after it, and says so when it starts. Anything else (no answer, a 5xx, a refusal of one read) keeps it running and
    trying. `roll secrets render --watch` does the same, its file left as it was.
  - **Dynamic credentials end with what used them.** Each lease is renewed at two thirds of the
    life it has left, and a renewal that got no answer, a 429 or a 5xx is tried again with a
    backoff, well before the lease ends (["Renewing leases"](#renewing-leases)); a restart revokes the ones it replaced once the old command has stopped, and the command's end
    revokes the last ones (best effort, a failure named by the lease's route). `--keep-leases`
    leaves them to their TTL.
- `roll secrets edit` opens the folder's own keys as a `.env` in `$EDITOR` (a file only you can
  open, 0600 or on Windows an access list of you and the Administrators set before its first byte,
  under `$XDG_RUNTIME_DIR` when there is one, removed after; vim and emacs started without their
  swap, backup, undo, viminfo, auto-save and lock files, which would keep values beside it or past
  a crash; other editors as they're configured) and applies what changed as one change: a set for
  each line changed or added, a delete for each line removed, against what it read (`if_seq`).
  A key whose value it can't show you (sensitive, or past a rule limited to some keys) isn't in
  the file and is named in its header ("Not shown, kept as they are"), as linked keys are; edit
  never sends anything about those, nor about personal keys. The import route's `replace` keeps
  them too, for any other client and older CLIs (the `…/import` row of the HTTP API).
  `set KEY --generate N` makes a random value of N letters and digits.
- `roll run` fetches the resolved values (`…/values`), adds them to the child's environment and
  execs the command. It writes no file, and it fails before running anything if a reference is
  unresolved. Variables already set in the shell keep their value unless `--override` is passed.
- What the command prints is masked in logs, as 1Password's `op run` does and GitHub Actions does
  for its own secrets: roll keeps the command as a child, reads the stream, and writes
  `<concealed by roll>` in place of any value it added, so a debug print doesn't put a key in a
  build log. By default stderr when it isn't a terminal, or in CI (`CI` set, where a PTY is a log
  too): it's diagnostics, never data. stdout is data as often as a log (`pg_dump > dump.sql`,
  `| gzip`, a dump over ssh), so it's masked only in CI and never into a file: nothing written as
  data is ever changed unasked. `--mask`, or `ROLL_MASK=1` in a pod's or a unit's environment
  where stdout is the log, masks both streams wherever they go; `--no-mask` neither. **Jenkins**
  writes a step's output to a log file, which roll can't tell from `> dump.sql`: set `ROLL_MASK=1`
  in the job's environment (`environment { ROLL_MASK = '1' }`), or stdout reaches its log unmasked
  while stderr is masked. A value is
  matched as it is, its JSON and URL encodings, each line of a multi-line one that has no spaces (a
  PEM key's lines, not a JSON file's `"type": …` lines), and, in a JSON value (a cloud key file,
  minified or not), the fields named as secrets (`private_key`, `client_secret`, not `token_uri`);
  values under 8 characters (`true`, a port) aren't masked. Output passes through as it comes, except a tail that
  could start a value, held until more comes or the stream ends (never on a timer: a
  block-buffered program can pause in the middle of a value).
- Masking is a guard against accidents, not a boundary. The command can print a value some other
  way (reversed, split, base64, Python's `ensure_ascii` JSON, `%2f`, `+` for spaces), and where
  two values overlap in the output only the first is concealed whole.
- A masked command runs as roll's child. The exit is the command's: its code, or the same SIGINT,
  SIGTERM or SIGHUP re-raised, so a shell loop stops on Ctrl-C. SIGTERM and SIGHUP (`docker stop`,
  systemd) are passed on, with or without `--watch`, and SIGINT unless roll's terminal sent it to
  the command too (so a `kill -INT` aimed at roll while it's in the terminal's foreground isn't
  passed on: send SIGTERM, or signal the command). A process the command leaves in the background gets 1 s of output after the
  command exits (then roll exits and its pipe closes): run daemons with `--no-mask`
  (`roll-cli/src/mask.rs`).
  Measured (release build, 2026-11-14, 400 MB through `cat`): with 300 values of 32 characters
  and a 3 KB key, about 330 MB/s on real logs and docs and 240 MB/s on random base64 (the
  worst case: every byte can start a value); about 1.2 GB/s with a handful of values. Unmasked,
  the same `cat` runs at about 3.5 GB/s. No command prints anywhere near that, so masking costs a
  real command nothing it notices; memory stays under 30 MB.

### A local `.env`

Many tools read only a file: Next.js, Vite, Prisma, Compose's `env_file`, an IDE's run
configuration. `roll secrets mount .env` gives them one that is never on disk, as 1Password
Environments' local `.env` and Doppler's `run --mount` do:

```sh
roll secrets mount .env -e development            # in one terminal (or a unit); Ctrl-C removes it
npx prisma migrate dev                            # in another: reads .env as usual
```

- `.env` is a named pipe (`mkfifo`, 0600) served from the `roll` process
  (`crates/roll-cli/src/secrets/mount.rs`). Each open of it gets the folder's values as they are
  now, written once (`--format dotenv`, quoted as `export`'s; or `json`, one object), and then the
  pipe closes. The moment a reader opens it, a new pipe is renamed over the path for the next one,
  so each reader has a pipe of its own: one that reads slowly still gets exactly one copy, never the
  next read's appended to it. Nothing is written anywhere else: no temporary file, no value in a log, an error or
  a command line.
- **Names that steer this machine's programs** (`NODE_OPTIONS`, `LD_PRELOAD`, `PATH`… the list
  `roll run` uses) are left out of the dotenv format and named once on stderr: direnv's `dotenv`
  and Node's `--env-file` load this file into an environment. `--allow NAME` serves one anyway.
  `--format json` is served whole, since a program parses it.
- **Several readers.** The mount always has a writer waiting on the pipe at the path, so a reader's
  open never waits, and each reader is served on its own. Readers that open while others are being
  served (two apps `turbo dev` or `concurrently` starts in one directory, Next.js's workers) each
  get a whole copy. Two opens at the same instant (before the mount has woken and put the next pipe
  in place) still share one pipe, and then each gets part of one copy, or one gets all of it and
  the other nothing: a named pipe can't tell its readers apart, and Linux shows no count of a pipe's
  readers. Tools that read `.env` at the very same instant are better run with
  `roll run -- <command>`.
- The values come from the local agent's cache ("A local agent"): the folder's digest is followed,
  so a change reaches the next read without logging in again. Reads are answered from memory for
  `--ttl` (`ROLL_CACHE_TTL`, 5 minutes by default; 0 asks roll at every read) after roll last
  confirmed the folder. A folder with a key that doesn't resolve doesn't start.
- **A read with no values.** A folder that stops resolving, or no answer from roll past the TTL
  (offline, a 5xx), gives that read `# roll secrets mount: <why>; no values this read` (dotenv) or
  `{}` (json), never part of the folder, and the mount prints the same line on stderr. A tool
  that starts with an empty environment has the reason in its `.env`.
- It logs in as every `roll secrets` command does. Once roll refuses it (a 401 after logging in
  again, a 403 or a 404 for the folder: the token revoked, the environment deleted) it removes the
  pipe and exits non-zero with roll's refusal. Ctrl-C, SIGTERM and SIGHUP remove it too.
- The path must not exist: a regular file there is never overwritten (`roll secrets import .env`
  then delete it, if it holds values). A pipe an earlier mount left (killed with SIGKILL) is taken
  over; it's known by its device and inode under `$XDG_STATE_HOME/roll/mounts`. A pipe another
  mount still serves, or one no mount made, is refused.
- In a git work tree, a path git doesn't ignore (`git check-ignore`) is added to the work tree's
  `.gitignore`, and the mount says so.
- **Watchers.** Every read writes to the pipe, which moves its modification time, so a watcher that
  compares times (chokidar's: Vite, nodemon) sees `.env` change once per read, its own reads
  included. The new pipe each reader gets adds no event of its own (one `change` per read with or
  without it). A change in roll is no event at all: a tool sees it at its next read. Measured on
  2026-11-24:
  - Next.js 15.5 doesn't watch a pipe: it reads `.env` when `next dev` starts and never again, so
    restart it after a change in roll.
  - Vite 8.3 reads `.env` once more after another tool's read, then stops: no restart, no loop.

  A tool that restarts on any change of a watched `.env` (nodemon told to watch it; 1Password
  documents this for older Vite) would see its own read as a change and loop. Run it with `roll run
  -- npm run dev` instead (the values in its environment, no file at all), or don't have it watch
  `.env`.
- Not on Windows, where a named pipe can't be opened as a file: `roll secrets mount` refuses there
  and says so; run the tool with `roll run -- <command>` (the values in its environment, no file),
  which Windows builds have ("On Windows").

### Docker builds and Compose

- **A build that needs a secret** (a private registry's token): BuildKit's secret mount, from
  `roll run`'s environment. The value is there for that one `RUN` step and in no layer; a build
  argument (`--build-arg`) would stay in the image's history.

  ```dockerfile
  # syntax=docker/dockerfile:1
  RUN --mount=type=secret,id=npm,env=NPM_TOKEN npm ci
  ```

  ```sh
  roll run -e production -- docker build --secret id=npm,env=NPM_TOKEN .
  ```

- **Compose**: list the variables without values and Compose passes `roll run`'s through, so
  nothing is written to a file:

  ```yaml
  services:
    api:
      environment: [DATABASE_URL, STRIPE_KEY]
  ```

  ```sh
  roll run -e development -- docker compose up
  ```

  `docker compose config` would print them: pass `--no-interpolate` or don't share its output.
- Checked on 2026-11-14 (Docker 29.9, Compose 5.6): the build step saw the value, `docker history
  --no-trunc` and the image's `Config.Env` held none of it, a Compose service saw it, and
  `docker compose config` printed it unless `--no-interpolate`.
### Running through an outage
`roll run --fallback FILE` (or `ROLL_FALLBACK`) also writes every cleanly resolved fetch to `FILE`,
as Doppler's CLI does. When rolld can't be reached, or answers with a 5xx, `roll run` starts from
the file, saying how old it is. A refusal (a revoked token, a 403, an environment that doesn't
exist) never falls back, and neither does a file older than `--fallback-max-age` (default 7 days).
- The file is AES-256-GCM, with a key derived (HKDF-SHA256, the file's own salt, info
  `roll-fallback-v1`) from `ROLL_FALLBACK_KEY` (at least 32 characters: a copied file can be tried
  offline), which wins over everything else; else, under `roll login`'s credential, from a
  secret kept in the login (`fallback_key` in the 0600 `logins.json`, 32 random bytes made at
  login, or the first time a fallback needs it for a login from before). The login's access token
  lasts an hour and its refresh needs roll, so a file keyed with it wouldn't open an hour into an
  outage; the login's secret lasts as long as the login, across refreshes, and `roll logout`
  forgets it (and with it, what the file holds). A file written under the access token (before
  this) still opens while that token is valid, and the next good fetch writes it under the
  login's secret. Else, from the token (`ROLL_TOKEN`). A workload identity's tokens change at
  every login, so it needs `ROLL_FALLBACK_KEY`, and a login that gets no answer goes on to the
  file. The secret is never printed, put in an error or passed on a command line.
- "Can't be reached" is a network error or a 5xx, from the login, the project's lookup or the
  values; a 4xx (a revoked token, a customer's key that refused: 423), a redirect, or an answer
  that isn't roll's never falls back. The 503s of a node with the wrong deployment key
  (`wrong_key`) and of an audit that has to be written and can't (`no_key`) are 5xx too, so the run
  starts from the file: its values were read, and audited, when they were fetched. With `--fallback`, rolld gets 5 s to connect and 30 s to answer.
- The project as asked for (`-p`), the project, environment, folder and fetch time are associated
  data: a file can't be swapped for another project's or environment's, or edited to look fresher.
- It's written 0600 through a new file renamed over the old one. Only what resolved cleanly is
  kept. A dynamic credential (`dynamic` in the answer: a database's short-lived login, a cloud's
  session) is kept with when its lease ends (the answer's soonest `lease_ends`, since it doesn't say
  which lease is whose; a server that doesn't say isn't kept from), under `roll:lease_ends` among
  the values, and is never served past it: a run from the file leaves it out, as a key that doesn't
  resolve (an error naming it, unless `--allow-unresolved`). roll revokes a lease when it ends, but
  in an outage it can't, so the file mustn't make a credential outlive its lease. A file written
  before this has no ends, and is read as it was until the next good fetch rewrites it.
- With `--env-file`, the file's `roll://` references are kept too, as they resolved (under their
  own text: no variable's name has `://`). Plain values are read from the env file again; a
  reference added since the last fetch can't start from the file, and says so.
- When the project can only be found by asking rolld (a name, or the token's own), the file's own
  project is used, and checked again when it's opened. `--watch` started from a fallback reloads
  the command once rolld answers.
- `roll secrets setup -p shop -e production --fallback [FILE]` remembers the fallback for the
  directory with its project and environment (`--fallback` alone adds it to the directory's own
  setup): `roll run` there then keeps and uses it without the flag. With no `FILE` it's a file of
  the directory's own under your config (`~/.config/roll/fallback/`, never the repo). It applies
  only when the run's project, environment and folder are all the setup's (a file is one
  folder's); `--fallback` or `ROLL_FALLBACK` names another, and `roll run --no-fallback` uses none
  for one run.
- `roll secrets agent --fallback FILE` keeps one too ("A local agent"), for every folder it reads;
  while it answers from it, its `/health` is 200 `degraded` (`answering from the fallback; roll
  unreachable`), and `roll secrets agent --health` exits 0, so a probe doesn't hold or restart it.
  A refusal makes it 503.

Tests: `roll_run_injects_an_environments_secrets_and_refuses_unresolved_references` (a fallback
under `ROLL_FALLBACK_KEY`, with env files) and
`a_logins_fallback_outlives_its_access_token_and_setup_remembers_it` (`roll login`'s secret through
an ended access token, the setup's fallback, `--no-fallback`) in `crates/roll-cli/tests/secrets.rs`;
the file's format is `fallback.rs`'s unit test.

### The shell

- `roll completions bash|zsh|fish|powershell` prints a completion script for every `roll` command
  (clap's): `roll completions zsh > "${fpath[1]}/_roll"`,
  `roll completions bash > ~/.local/share/bash-completion/completions/roll`,
  `roll completions fish > ~/.config/fish/completions/roll.fish`.
- With [direnv](https://direnv.net), a directory's environment loads as you `cd` into it. After
  `roll secrets setup` has picked the project and environment for the directory, its `.envrc`:

  ```sh
  eval "$(roll secrets export --format shell)"   # single-quoted, so $, ` and quotes stay as they are
  watch_file ~/.config/roll/secrets.json          # a new setup reloads it
  ```

  `direnv allow` once. Every process the shell starts then sees the values, and they change only
  on `direnv reload`: for a server, `roll run [--watch]` keeps them to the one command and follows
  changes. Each load is one audited read. A value whose name steers the shell or its programs
  (`PATH`, `PROMPT_COMMAND`, `LD_PRELOAD`, `NODE_OPTIONS`…, `roll run`'s list) isn't exported:
  direnv shows the `not set here (…)` line naming it, never its value, and
  `roll secrets export --format shell --allow PATH` exports one anyway.

### Runtime resolve for services (roll apps)

roll apps (docs/apps/) deploys a service into an environment and injects that environment's
secrets when the service starts. rolld's `ForApps` (`crates/rolld/src/secrets.rs`) is apps'
`SecretSource`: the service's own project's environment of the same name, resolved as
`app:<svc>`, only where the project stands for the service (`Workspace::trusts`). A project or
environment roll secrets doesn't have is no variables (a service needn't use secrets); an
unresolved reference or a dynamic credential fails the deploy, saying which: roll apps reads with
`dynamic = false`, so a dynamic key is named in `Values.dynamic` and refuses the deploy before
anything is issued (no role made, no lease kept for a deploy that's refused). It uses one call:

- **In process**: `Secrets::values(project, env, path, true, Some("app:<service>"), &caller)`
  returns `Values`: a map of `Value`s (redacted in `Debug`, zeroized on drop), `problems` (fail a
  deploy on any), `dynamic` (keys holding a short-lived credential: refuse them for a service that
  scales to zero) and `linked` (keys from links, whose addresses a container network may need
  rewritten). The caller is `Caller::consumer("app:<service>")`, or `Secrets::untrusted(project,
  &caller)` for code nobody vetted. Dynamic links issue leases owned by the consumer, and the call
  is audited as `resolve` by `app:<service>`. `Secrets::digest(project, env, path, &caller)` (no
  decryption, unaudited) moves whenever the values would: compare it to decide a redeploy.
- **Showing them is the asker's read.** apps' `…/variables/values`, shell, files and job output
  show what the service got, so `ForApps::may_reveal` reads the environment again as the person or
  token asking (`Secrets::values_seen_by`: the service's read, shared values only, with the
  asker's rights, audited as an export by `app:<service> (shown to <who>)`). Every key shown must
  resolve for them, so staging's `${production.KEY}`, an import or a base they can't reveal is a
  403, never a partial answer; a shell asks for sensitive values too, and each `roll://` variable's
  key in its own folder.
- **Preview environments are untrusted themselves.** An ephemeral environment that wasn't made
  `trusted` never reads a protected environment, whoever resolves it: an app deployed into a
  preview's environment as `app:<service>` gets its overrides and the unprotected rest, never
  production's values. Its digest leaves the protected base out the same way.
- **Over HTTP** (another node or process): `POST …/environments/{env}/resolve`
  `{"path": "/", "consumer": "app:<service>", "seal_to": "<seal key>", "seal_version": 2}`.
  With `seal_to` the answer is one sealed box ("Sealed boxes", below: `roll-seal-v1` to an X25519
  key, `roll-seal-v2-p256` to a P-256 key, the same boxes as docs/code/agents.md, "Endpoints"), so
  the values are never in the clear outside the process that holds the private key. The key is
  checked before anything is read: neither format's is a 400, and so is an X25519 key in a FIPS
  build ("A FIPS build"). Its associated data, also the answer's `context`:
  - `seal_version` 2: `roll-secrets:v2:<project>:<env>:<folder>:<consumer>`, the folder in its one
    spelling (`/`, or `/api` for `/api/`), so a box for one folder doesn't open as another. No
    version 1 context starts `roll-secrets:v2:` (projects are `prj_…`).
  - 1, the default, for clients from before 2: `roll-secrets:<project>:<env>:<consumer>`, which
    names no folder.

  `seal_version` without `seal_to` is a 400. Without `seal_to` the answer is plain JSON over the
  internal API. (`seal_version` names the context's layout; a box's own `v` names its format.)

### Sealed boxes

Everything roll seals to a key someone else holds is one of two boxes (`crates/roll-seal`, the
one implementation in Rust; each runtime client and the dashboard have their own, checked against
the same vectors): sealed resolves, backups (`roll secrets keygen`), signed syncs, secret
requests' answers, and the agents' keys sealed to a daemon, a CI runner or a pool host. Which one
is the recipient's key's choice, by its length; a box's `v` says which it is, compared whole (a
`u8` on the server: `4294967297` isn't anything).

| | `roll-seal-v1` | `roll-seal-v2-p256` |
| --- | --- | --- |
| `v` | `1` | `2` |
| Recipient's key | X25519, 32 bytes (43 base64url characters) | P-256, the 65-byte uncompressed SEC1 point `04 ‖ x ‖ y` (87 characters) |
| Key agreement | X25519 with a fresh key pair (an all-zero secret is refused) | ECDH on P-256 with a fresh key pair; the secret is the shared point's x-coordinate (32 bytes) |
| Key | HKDF-SHA256, salt `epk ‖ recipient` (64 bytes), info `roll-seal-v1`, 32 bytes | HKDF-SHA256, salt `epk ‖ recipient` (130 bytes), info `roll-seal-v2-p256`, 32 bytes |
| Cipher | AES-256-GCM, a random 12-byte nonce, the context as associated data | the same |
| In a FIPS build of rolld or roll | refused: sealing to, opening and making an X25519 key | the only box, on aws-lc's FIPS 140-3 module |

Both are `{"v", "epk", "nonce", "ct"}` in JSON, each field base64url without padding, `ct` the
ciphertext with its 16-byte tag; `epk` is the sender's ephemeral public key in the recipient's
format. The associated data (the context) is whatever the use binds, unchanged by the format: a
sealed resolve's is project, environment, folder and consumer (above), a backup's its project, an
endpoint key's its endpoint. A box opens only with a key of its own format: a `v: 2` box never
opens with an X25519 key of the same 32 secret bytes, nor a `v: 1` box with a P-256 one.

- **Who chooses.** The key does. A client makes a P-256 key when asked, through an option named
  `p256` in each one (`generateKeyPair({ p256: true })`, `GenerateKey(KeyOptions{P256: true})`,
  `generate_key(p256=True)`, `SealKey.generate(true)`, `SealKey.Generate(p256: true)`,
  `generate_key(p256: true)`), and X25519 otherwise, since a server from before v2 refuses a 65-byte
  key. A FIPS build of rolld makes P-256 keys where it makes them itself (a secret request's key)
  and `roll secrets keygen` makes one with `--p256` or in a FIPS build of roll. A daemon's seal key
  is X25519 unless its config.toml says `[seal] p256 = true` (docs/code/agents.md, "Endpoints").
- **The ordinary build** seals and opens both, v2 through aws-lc-rs as a FIPS build does (the
  module only in a FIPS build), v1 as before.
- **Vectors.** `sdk/testdata/seal-v2-p256.json` is a v2 box `@roll/secrets` sealed to the P-256
  key whose secret is the bytes 1..32: roll-seal, and each of the six clients' suites, open it,
  and refuse it for another folder, as `v: 1`, and with an X25519 key. Each suite's v1 vectors are
  unchanged. `agents-seal.test.ts` pins a v2 box from a fixed ephemeral key that agent-host opens.

### roll search's inference endpoints

A roll search cluster's inference endpoint (the model a `semantic_text` field embeds with, a
reranker, a completion) can take its provider key from a key of the project whose canvas holds the
cluster, instead of a key pasted into it: the Inference tab's "A roll secret", or
`roll search inference create … --secret OPENAI_API_KEY` (`--environment`, or a
`roll://ENV[/folder]/KEY` reference). Rotating the key then updates every endpoint keyed by it.

- `POST /v1/search/clusters/{id}/inference/secrets` `{inference_id, task_type?, config, secret:
  {project?, environment, path?, key}}` (`config`: the `_inference` body without
  `service_settings.api_key`; `project` only when the cluster is on several canvases) reads the key
  as the caller (`reveal`, audited `secrets.reveal`; a protected environment's rules apply, a
  sensitive key is refused, and so is a dynamic credential, which ends with its lease), creates the
  endpoint with it through the cluster's own `_inference` API (which seals it, as any key), and
  makes a `search-inference` sync as the caller. The route needs `admin` on the cluster (it changes
  the cluster as the console does) and the project must stand for the cluster
  (`Workspace::trusts`). `GET` on the same route lists the endpoints that follow a secret and the
  projects whose secrets may key one.
- The sync pushes the key whenever its value changes (the sweeper; `POST …/syncs/{id}/run` pushes
  it now, the tab's refresh), as its maker. It pins where the endpoint sends the key: a SHA-256 of
  canonical JSON of its service, task type, service settings (all but `api_key`, `rate_limit`,
  `num_allocations` and `adaptive_allocations`: a URL, an Azure resource and deployment, a target,
  a host) and all of its task settings (they can carry headers, and `custom`'s request). On any
  difference the push refuses, so someone who may change the cluster but not reveal the key can't
  recreate or repoint the endpoint and wait for the next rotation; creating it again from the
  Inference tab binds it anew. One window stays: the endpoint recreated in the milliseconds
  between the push's check and its `_update`, which calls the service with the key before it
  answers. The push compares the answer's pin too, so that case fails loudly (an error log line
  and the sync's error say to rotate the key) rather than passing unseen. Its errors name
  the endpoint and Elasticsearch's error type, never the provider's message (it can quote part of
  a key).
- The secret is the endpoint's `api_key`, so it keys the services that take one (OpenAI, Azure
  OpenAI by key, Cohere, Anthropic, Google AI Studio, Mistral, Voyage AI, Jina AI, DeepSeek, Hugging
  Face). A service with other credentials (Amazon Bedrock's access keys, Vertex AI's service
  account) refuses an `api_key` when the endpoint is made (`unknown to the [service] service`), so
  no sync is made; the tab offers "A roll secret" only for the others.
- Deleting the endpoint from the tab deletes its sync; one deleted another way leaves the sync,
  whose next push says the endpoint is gone. Deleting the key leaves the endpoint its last value.
- A branch of the cluster (`POST …/branches`, or a create with `parent`) copies its endpoints,
  sealed keys included, and keeps them working there (its `semantic_text` fields go on embedding).
  The sync follows the cluster it names, never its branches: rotating the key leaves each branch
  the value it copied, and deleting the endpoint and its sync leaves theirs. The tab's delete names
  the branches copied since the endpoint was bound (`bound_at` in `GET …/inference/secrets`); delete
  the endpoint there too, or rotate the key at its provider. Pausing them on the branch instead
  (as inherited SLM policies are) would stop a branch's embedding, its main use.
- The sync names the cluster by its id (`srch_…`, never a name: a name has no `_`) and pushes
  through roll search's control plane (`/v1/search/clusters/{id}/request`, on the cluster's owner
  on a fleet), not the cluster's endpoint, so its Basic auth user and IP allowlist don't apply. A
  deleted cluster (kept for restoring or not) is no cluster: a push fails, the sync shows the
  error and keeps its last digest, and nothing goes out. A restore, under its own name or another,
  keeps the id, so the next try (or `POST …/syncs/{id}/run`) pushes the current value to it; a
  cluster that took the old name never gets it.
  The Elasticsearch `_inference` API is unchanged: clients there send keys.

### Checks, sandboxes and previews

- **Checks**: `secrets = "development"` (or `"staging:/api"`) on a `[checks.<name>]` table in
  `roll.toml` gives the check that environment's values, under the table's own `env`. The repo must be
  on a workspace project's canvas. A protected environment never reaches a check, and neither does
  one with an unresolved reference (the check fails and says which). The consumer is
  `check:<owner/repo>#<check>`. A check's output becomes its summary, so every secret value of 6
  characters or more is replaced by `***` there. A value cut in half by the summary's length limit
  can still show in part.
- **Containers never carry values on a command line**: `docker create --env NAME` takes the value
  from the docker CLI's own environment (owner-readable only), and names docker reads itself
  (`DOCKER_*`, `PATH`, proxies…) go in a private env file. On Fargate the env travels in the run's
  bundle, as before.
- **Sandboxes**: `POST /v1/code/agents/{owner}/sandboxes` takes `secrets: {project, environment}`.
  The project must have one of the owner's repos on its canvas. Managing the code owner isn't
  enough: whoever creates the sandbox must be able to reveal the environment (or the folder asked
  for) themselves, as roll secrets answers them (`Secrets::caller_of`: their session, a roll token's
  rules, or the operator). Their rules also decide references and imports. Anyone else gets a 403
  and nothing is copied. A roll code owner token isn't anyone to roll secrets, so it can't copy
  secrets, and an agent token never manages the owner. The sandbox records who copied them
  (`secrets_by`, the maker: an admin's session is the person), and the read is theirs in the audit
  log (its actor), resolved for `sandbox:<id> for <principal>`. Only where they came from is kept
  (`secrets_from`: project, environment, the variables' names), never the values: at the sandbox's
  create and at each start roll code reads them again as the maker may now
  (`Secrets::values_as_maker`: the check and the read in one call, untrusted, not a runtime), so a
  rotated value reaches it at its next start. Once the maker may not (`maker_unreachable` or not
  allowed), the sandbox starts without those variables (`secrets_dropped`). Only the variables it
  copied count: a key of the folder that doesn't resolve for an untrusted read (`${production.X}`,
  production being protected, or a reference to a deleted environment) stops nothing that didn't
  copy it, and a copied one that doesn't resolve is left unset and named with why
  (`secrets_unset`). An environment deleted but still in its recovery window, or one of a project
  deleted but still in its window, holds the sandbox's create and start (they wait), so recovering
  it brings the values back; once it's purged or the window has closed, the sandbox starts without
  them (`secrets_dropped`). A sandbox made before
  `secrets_from` was kept only has its maker asked whether they can still act (`maker_acts`), and
  keeps what it was made with; delete it and make another to get fresh reads
  (docs/code/http-api.md, "Sandboxes").
- **Previews**: roll previews (docs/previews.md) makes an ephemeral environment per change (see
  "Ephemeral environments") and resolves it as `preview:<slug>`. A preview runs a change's code, so
  it resolves with `"untrusted": true`: an ephemeral environment based on a protected one gets its
  overrides and links, never the base's values.
- **Untrusted consumers.** Anything that runs code nobody vetted resolves untrusted
  (`Secrets::untrusted` in process, `"untrusted": true` over HTTP): no protected environment is
  read, asked for or reached through a reference, an import or a base, whatever the caller may
  otherwise do, and no dynamic credential is issued (it's left out and named in `dynamic`: a
  GitHub App token, an AWS session or a database login would act for the project until its lease
  ends). Checks and sandboxes always are; so are untrusted previews, and roll apps reading one.
- **roll tasks** runs functions in the user's own app, so it has no environment to inject. The app
  itself uses `roll run` or the resolve call.

`code_control::SecretEnv` is the one interface roll code uses, and `crates/rolld/src/secrets.rs`
(`ForCode`) implements it.

#### Leaked secrets don't land

A change that adds the value of a secret of its repo's project gets a `secret_leak` blocker, so it
can't be queued or landed: `adds the value of STRIPE_KEY (production): rotate it and remove it from
the change`. The blocker names keys and environments, never the value or the line.

- **What is checked.** The lines the change adds since its merge base (its own diff, so the check is
  O(change)). Each added line gives candidates: every run of `[A-Za-z0-9_\-+/=.:@~]`, the right-hand side
  of `KEY=VALUE` and `key: value` (quotes and a trailing `,` or `;` stripped), and the whole trimmed
  line, kept only if it looks like a credential (`credential_like`): at least 12 characters, two
  kinds of character with a digit or a capital among them, 3 bits of entropy a character, and never
  a URL without a password. Configuration kept as an environment variable (`https://shop.example`,
  `production`, `staging-database`) never blocks a landing; a low-entropy password can slip
  through. Binary files, files over 1 MiB and lines over 4 KiB are
  skipped, and at most 20,000 candidates are checked per change.
- **How it matches.** `Secrets::leaks` (`crates/roll-secrets/src/leaks.rs`) fingerprints each
  candidate with the project's data key and compares it with the stored `fp` of every secret, in
  every environment, that holds a value (plain values and managed links; live and dynamic links
  store none). Nothing is decrypted. Candidates shorter than 8 characters never match, so values
  like `true` or `8080` don't block. Every project that has the repo on its canvas is checked.
- **When.** The answer is computed before a change is queued or landed and when a single change is
  read, and cached per head with the merge base it was found from. A secret set after a head was
  checked is caught when the head or its merge base moves. A repo on no project's canvas, or a
  server without roll secrets, gets no blocker; if roll secrets can't answer, the change isn't
  blocked and the check runs again next time.
- **Values already in a repo.** A change is checked for what it adds, so a value that landed
  before (before the repo was on the canvas, or before the secret was set) is found by a scan:
  `GET /v1/code/repos/{owner}/{name}/leaks` (the repo's managers; in the Secrets surface, Access,
  "Values in code") reads the default branch's head tree with the same candidates and limits
  (text files up to 1 MiB, lines up to 4 KiB, 20,000 files and 200,000 candidates, then
  `truncated`) and answers each match as `{key, environment, folder, path, line}`, never the value. With
  `?history=N` (at most 1,000) it also reads what each of the last N first-parent commits added
  and lists the commits that added a value, `{key, environment, folder, changeset, path}`: a value removed
  since is still in the history anyone with the repo can read, so it's out and needs rotating.
- **Bounds.** A scan reads at most 256 MiB (files for the head, patches for history) and keeps at
  most 32 MiB of candidates, then says `truncated`; two scans run at once per server. It names
  keys and environments of the projects with the repo on their canvas to the repo's managers, as
  a blocker does on a change. A project's check also covers the values other projects share with
  it, each fingerprinted with its own project's key and named by that project
  (`platform/production`).
- **What it tells.** A blocker says a value is a secret's, so a writer of the repo could confirm a
  guess at a value they may not reveal by pushing it. That's accepted: they confirm a guess they
  already hold (never learn a value), only credential-like guesses count, every guess is a pushed
  change in the repo's history, and the alternative, landing a live credential, is worse. A
  project whose secrets its repo's writers must not even confirm keeps the repo off its canvas.
- **Way around.** Rotate the secret and remove the value from the change. For a false positive, an
  admin lands with `bypass` (on a queue repo, the queue bypass; on a direct-land repo, the bypass of
  review rules, which now covers `secret_leak` too), audited as `secret_leak_bypass`.

#### When a value leaks

A value found where it shouldn't be is a leak whether or not the change ever lands: the change is
pushed, and whoever can read the repo has it. roll's own tokens are revoked when they leak
(`Access::revoke_leaked`). A *managed* key (a link roll issues and rotates: a database login, an
IAM user's keys, Atlas, Snowflake, the SaaS rotators) can be rotated by roll too, since roll
holds its rotator. Rotating one is what GitGuardian's remediation playbooks and AWS + GitGuardian's
webhook design do.

- **What counts as found.** A roll code change's added lines and a repo scan ("Leaked secrets don't
  land"), and `POST …/leaks` with `leaked: true` (the caller's text was published: a paste, a
  public repo, an outside scanner's report; it matches only values the caller may reveal). A plain
  scan (`roll secrets scan`, a pre-commit or pre-receive hook, roll MCP's guard) is text that hasn't left yet, so
  it reports values and never rotates. GitHub's secret scanning reports only roll's own token
  formats, which roll-access revokes.
- **roll's own tokens in it.** Text that has left also goes to roll-access, which revokes each live
  roll secret in it (`rlt_`, `rlo_`, and every other product's prefix it knows: `rlk_`, `rpb_`,
  `rlq_`…), audits it and mails its person, as for a landing or GitHub's secret scanning
  (`Workloads::revoke_leaked`, then `Access::revoke_leaked`; outside any write). That's `POST
  …/leaks` with `leaked: true` ("text … reported published"), a push let through with break glass,
  and every push roll code's GitHub App reads ("GitHub repository …", private repositories too,
  whatever the scan's budget says). Whether anything was revoked is never in the answer. A decoy is
  never revoked this way ("Decoys").
- **Live links.** A live link stores no value, so what's matched is its value's fingerprint as a
  digest last read it from the product (`live_fingerprints`: written when a digest's read finds it
  changed, at most every 10 seconds per link and node, and taken only at the resource's current
  generation, so a value roll rotated away stops matching at once). A scan never asks a product.
  A live link whose folder no digest has read (no `roll run --watch`, deploy, sync or `…/digest`
  since it was linked or since its product changed it outside roll) isn't found until one does,
  and a credential changed outside roll without telling it (`source_changed`) matches its old
  value until the next digest reads the new one. Its resource's credential is one for every
  environment that links it: a leak rotates it once (`…/rotate`'s live rotation, which needs
  `admin` from a person).
- **The event.** Each folder that leaked gets `secret.leaked` in the project that holds the value.
  It goes out once a day for the same keys and place, and also whenever a rotation starts. It
  carries `rotatable: true` when roll can rotate one of the keys, meaning a shared managed or live
  link. A person's personal value, a stored value, and a dynamic link are never rotatable.
- **The alert.** Each shared value it matched is a `leaked` finding on Health until the key holds
  another value ("Leak alerts", under Health): with `leaks.rotate` off, that's where Rotate is.
- **Plain keys** ("Plain keys") never match: configuration is meant to be in code.
- **`leaks.rotate`, a project setting** (`PATCH /v1/secrets/projects/{project}
  {leaks: {rotate}}`, an admin's, audited as `leaks.rotate`; Settings, "Leaked keys";
  `roll secrets leaks managed|off`; Terraform's `roll_secrets_project` `leak_rotate`; held at
`managed`, and new projects born so, under roll secrets' policy, "Guardrails"):
  - **`off`** (the default, and every existing project's): nothing rotates. The change's
    `secret_leak` blocker lists where the key can be rotated (`rotate: [{environment, folder}]`),
    and the dashboard gives it a Rotate button. The button calls `…/secrets/{key}/rotate` as the
    person who clicks it, with their own rights (`write` there).
  - **`managed`:** each leaked managed credential, and each leaked live link's resource, rotates at
    once, through the same rotate path as `…/rotate` and the schedule, with **no grace**. The leaked value is the old one, so the old
    credential is retired now and revoked as soon as the new one is stored. A failed revoke goes to
    the sweeper and is retried a minute later. Whatever still holds the old value stops working
    until it reads again. A live link's resource is queued (`leak_rotations` state `queued`) and
    rotated by the sweeper within seconds, each claimed in a write first: its product can take
    minutes (roll apps redeploys for up to 15), and what found the leak (a change's read, the
    merge queue, a land, a push scan) never waits for it. The queue goes oldest first, four at a
    time on the lease holder, and a project has at most one in flight across the fleet, so one project's
    slow redeploys hold up no other's (nor one resource linked from two projects: it rotates in
    one, and the other then finds it rotated). The claim checks that the key still holds the leaked
    credential: one whose resource was rotated since (by hand, say) rotates nothing (`outcome`:
    "already rotated (on another credential since the leak)"); one relinked since to another
    resource, or to none, is `failed`, and the key is failing on health (`rotation_failing`):
    nothing rotated the leaked resource, so rotate it where it lives. Its `rotation.succeeded` or
    `rotation.failed` follows the `secret.leaked` event.
- **Who may report a leak that rotates.** roll code's own finds (a change's added lines, a repo
  scan) rotate as `roll:leaks`: nobody's say-so starts them. A report (`POST …/leaks` with
  `leaked: true`), or a push let through with break glass, rotates a key only where the reporter
  itself may rotate it through `…/rotate`: `write` at its environment and folder for a managed
  key, and `admin` there for a live link's resource, which every environment linking it shares. A
  caller without that right (a CI token that may only `read` and `reveal`, a developer who may
  `write` but isn't an admin, a workload identity's login) still reports it: the event goes out
  with `reported: true`, `rotatable: true`, `rotating: false` and
  `reason: "the reporter may not rotate it"`, the answer's match carries `not_rotated` (which
  right it needs, and where), and nothing rotates. A live link's resource rotates later, on the
  sweeper: its queued row keeps who reported it (the person behind a person's token or an admin's
  session, else the token's id; never a token itself), and the sweeper asks again, as they are
  then (`maker_reaches`), before it claims it. A reporter who may no longer rotate it leaves it
  failed, on health's `rotation_failing` with "the reporter may no longer rotate it", for someone
  who may. Reading a value is never the power to cut it (roll MCP leaves `leaked` out of
  `secrets_scan` for the same reason).
- **At most once an hour per key.** Whatever found the leak, a key rotated for one isn't rotated
  for another within the hour: `leak_rotations` keeps the environment, folder and key each
  rotation was found by, and a key sharing the credential counts too. A leak of its new value
  within the hour is recorded with `rotating: false` and `reason: "rotated within the hour"`, each
  time it's reported, and rotates nothing. So revealing each new value and reporting it again
  can't churn the key against the vendor. A key linked to a public certificate is held longer,
  by its registration's renewal cap ("Publicly trusted certificates"): `reason: "already rotated"`,
  and nothing is revoked.
- **Where approvals are needed.** A leak never rotates a key in an environment, or a folder, that
  needs approvals (a protected environment with `approvals` ≥ 1, or a folder policy). Instead it
  opens a change request for the rotation (`action: "rotate"`, its one item the key, `rotated`),
  and the event says so (`requests`). Nothing is issued until the request is applied with its
  approvals. Applying it rotates the key with no grace, as above. A rotation that fails then leaves
  the request as it was. The request keeps the credential that leaked: if the key is on another
  one by the time it's applied (rotated by hand or on schedule meanwhile), applying it issues
  nothing and answers `state: "applied"` with `outcome: "already rotated (…)"`, so it never cuts
  a credential that didn't leak. A scheduled rotation of the leaked credential applies every
  request still waiting for it the same way (`request.apply`, `request.decided`).
- **Once.** A credential is claimed in `leak_rotations` (by environment and credential id, with the
  folder and key it was found by) in the same write as the event, before anything is issued. So one leak rotates it once, on one node,
  however often the change is read again. After the rotation the stored value differs, so the old
  one no longer matches. A live link's resource is claimed as `live:<kind>:<ref>:<generation>`:
  its rotation moves the generation, so a request for the one before finds it already rotated. A rotation that failed, or whose node stopped, is claimed again when the
  same value is found an hour later or more. A live link's queued rotation whose node stopped
  after claiming it doesn't wait for that: once no rotation of its resource is running (a lapsed
  one is recorded first, and moves the generation), the sweeper puts it back in the queue, where
  the claim's check (above) keeps it from rotating a credential twice. After three claims that
  never finished it's failed, on health's `rotation_failing`. A rotation waiting in a change
  request isn't claimed again: its reviewers decide.
- **Audit and events.** The rotation is `secrets.rotation_succeeded` by `roll:leaks`, with
  `rotation.succeeded` carrying `via: "leak"` and `grace_minutes: 0`, and the value change before
  it is `secret.changed` via `rotation`. A failure is `secrets.rotation_failed`, with
  `rotation.failed` `{reason, via: "leak"}`, and health's `rotation_failing` until a rotation
  works. Events, logs and errors name keys, folders and the provider's step, never a value.
- **Default for new projects.** `off`. A rotation with no grace cuts every consumer that hasn't
  read the new value. A change that's blocked from landing has leaked only to the repo's readers,
  so the team's call is often right there. A project whose repos are public, or whose consumers
  re-read on a change (`roll run --watch`, the SDKs' watchers, roll apps), should turn it on.

#### Credentials roll doesn't hold

The check above only knows values roll secrets already holds, so a newly pushed AWS or Stripe key
would land silently. The same pass also looks for credentials by their shape, as GitHub's push
protection and GitGuardian do, with roll's shared detectors (`roll_auth::credentials::find_all`):
AWS access keys, GitHub, Slack, Stripe live, Google, Anthropic and OpenAI keys, PEM private keys
(the whole block, which may span lines) and roll's own checksummed tokens.

- **What is checked.** Each run of lines the change adds since its merge base (O(change), with the
  limits above: no binary files, files over 1 MiB or lines over 4 KiB). A match counts when roll
  secrets doesn't hold it (it's matched by fingerprint with the candidates; one roll holds is a
  `secret_leak`), it isn't obviously a placeholder, and the repo's allow-list doesn't keep it. At
  most 200 are kept per change; the first 20 are shown and one more line counts the rest. Without
  roll secrets on the server it still runs, and nothing counts as stored.
- **What it says.** A `secret_unstored` notice on the change ("Worth knowing"), naming the kind,
  file and line, never the value: `adds what looks like an AWS access key at deploy.py:2, which roll
  secrets doesn't hold: store it as AWS_ACCESS_KEY_ID (roll secrets scan --store
  AWS_ACCESS_KEY_ID=deploy.py:2) and read it with os.environ["AWS_ACCESS_KEY_ID"], or allow it in
  .roll/secrets-allow`. It carries `path`, `line` and `fingerprint`. The key's name comes from the
  variable the value is assigned to on its line (`const stripeKey = "…"` gives `STRIPE_KEY`; a
  generic `token:` holding a GitHub token gives `GITHUB_TOKEN`), else from its kind; the read is the
  file's language's (`process.env.X`, `os.environ["X"]`, `std::env::var("X")`, `os.Getenv("X")`,
  `ENV["X"]`, `System.getenv("X")`…, `${X}` for configuration).
- **Blocking.** A repo makes it a blocker in `roll.toml` on its default branch's head (never the
  change's):

  ```toml
  [secrets]
  unstored_credentials = "block"   # default "warn": a notice
  ```

  An admin `bypass` lands over it, as over `secret_leak`, audited as `secret_unstored_bypass`.
  A credential its provider said is revoked or invalid (a fresh answer of the validity checks
  below, on the repo's own change) doesn't block: it stays a notice that says so. One not tried
  yet, not tried at all, or live blocks. Blocking fails closed: while roll secrets can't say which values it holds, every credential
  counts as unstored (tried again at the next look), and a change whose diff can't be read is
  blocked with "couldn't check this change for credentials".
- **The placeholder rule** (`credentials::placeholder`). With the match's known prefix (`sk_live_`,
  `AKIA`, `ghp_`…) set aside, it's a placeholder when a part of it (split at `_` and `-`) starts or
  ends with `example`, `fake`, `dummy`, `test`, `sample`, `placeholder`, `redacted` or `changeme`
  (any case), or when it repeats one character 8 times in a row (`sk_live_xxxxxxxx…`). AWS's
  documented `AKIAIOSFODNN7EXAMPLE` never matches at all, and values like `x`, `***`, `<your key>`
  or `${KEY}` don't have a credential's shape. A private key's block is never a placeholder (its
  base64 repeats `A`): allow test keys instead.
- **The allow-list.** `.roll/secrets-allow`, read from the default branch's head for landings and
  from the working tree's top for `roll secrets scan`. One entry a line, `#` starts a comment: a
  fingerprint (`sha256:` and the first 24 hex digits of the value's SHA-256, as the notice and the
  scan show it) keeps that value anywhere; anything else is a path glob, matched with roll code's
  shared table (`*` within a segment, `**` across segments, no `/` matches the name at any depth)
  and keeping every match in those files. At most 64 KiB and 1,000 entries are read.

  ```
  # test fixtures
  tests/fixtures/**
  *.pem
  sha256:3f7c0a9e1b2d4c6e8f0a1b2c
  ```
- **The fix offered.** `roll secrets scan --store [KEY=]FILE:LINE` (below) reads the value from the
  file on the author's machine, sets it as a new key of the folder's environment and prints the
  line to write instead. roll never rewrites the change.
- **Store in roll.** On the change page each `secret_unstored` notice (or blocker) has a "Store in
  roll…" button for the repo's writers: a dialog with the suggested key (editable) and an
  environment picker, then the read to write instead with a copy button. Behind it, `POST
  /v1/code/changes/{id}/unstored/{fingerprint}/store {key?, environment?, path?}`
  (docs/code/http-api.md): roll code finds the notice on the change's current head, reads the value
  from the change's own blob at its path and line, and hands it in process to roll secrets
  (`Secrets::store_found`), which never returns it:
  - **The project** is the one the repository is trusted for (`counts_for_repo`, which asks
    `Workspace::trusts`): the operator's projects with the repo on their canvas, and a person's only
    for their own repositories. Canvas membership alone never counts, so a person who puts someone
    else's repository on their canvas gets a 422, not its credentials.
  - **The environment and folder** default to what the repo's `roll.toml` gives its checks (the first
    `[checks.*] secrets = "staging:/api"`, from the default branch's head) when the project has that
    environment, else `development` and `/`. The dialog lists the environments the caller may read.
  - **Who.** A writer on the repo, and then roll secrets asks the request's own grant, session or
    operator token for `write` in the folder, as any write: a roll token that may only read gets a 403.
  - **Only the repo's own changes.** An outsider's change (`trusted: false`, a fork's pull request)
    has no button, and the routes answer 409, whoever approved its run: its credential is whoever
    sent it, and storing it would put a value someone outside chose (their `DATABASE_URL`, their
    `sk_live_` key) into the project the repo is trusted for.
    It's one change attributed to the caller, or a change request where the environment is protected
    or a folder policy asks for approval. A key the folder already has is refused (409), never
    overwritten.
  - **What's kept.** roll secrets audits the write as every write; roll code's audit log says
    `secret_unstored_stored` with the key and where, never the value. The answer is `{key, project,
    environment, path, file, line, replacement, change, request}`.

  Until the author changes the code, the change adds a value roll secrets now holds, so it reads as
  a `secret_leak` on its next head.

#### Is it live? (validity checks)

A found credential may already be revoked, or may be the key production runs on. As GitGuardian's
validity checks do, roll secrets can ask the credential's provider whether it still works, so a
live one is handled first. It contacts the provider, so it's off until a project's admin turns it
on (`PATCH /v1/secrets/projects/{project} {validity_checks: "on"}`, `roll secrets validity-checks
on`, or Validity checks in the project's environments settings), audited as `validity.checks`.

- **What's checked.** Nothing that would trip a canary. For each kind:

  | Kind | How | Account it names |
  | --- | --- | --- |
  | AWS access key | read offline from the key id, never tried (below) | the AWS account |
  | GitHub token | `GET https://api.github.com/user` | the login |
  | Stripe live key | `GET https://api.stripe.com/v1/balance` | |
  | Slack token | `POST https://slack.com/api/auth.test` | the team id |
  | OpenAI API key | `GET https://api.openai.com/v1/models` | |
  | Anthropic API key | `GET https://api.anthropic.com/v1/models` | |
  | roll's own tokens (every roll prefix) | neither tried nor looked up: one answer for all | |

  - **AWS isn't tried by default.** `sts:GetCallerIdentity` is exactly what AWS canary tokens
    (canarytokens.org's, GitGuardian's) alert on. An access key id carries its account: after the
    `AKIA`/`ASIA` prefix it's base32, and bits 1–40 of its first 6 bytes are the account number
    (`credentials::aws_account`; ids whose fifth character is `I` or `J` predate that and say
    nothing). So the answer is `unknown` with that account, and nobody is asked. An operator who
    wants AWS keys tried sets `ROLL_SECRETS_VALIDITY_AWS_LIVE=on`. rolld then signs a
    `GetCallerIdentity` to `https://sts.amazonaws.com/` with the found pair: the secret access key
    next to the key id, which is the nearest 40-character base64 word within 5 lines
    (`credentials::aws_secret_near`). It never sends one for an `ASIA…` session key, a key with no
    pair, or a canary's.
  - **Canaries.** A key whose account is one canarytokens.org's AWS tokens (and their look-alikes)
    are issued from is never tried. That's a bundled list of the accounts public secret scanners
    know. The operator adds their own with `ROLL_SECRETS_VALIDITY_CANARIES` (`aws:123456789012`,
    any provider's `provider:account`, or a credential by fingerprint, `sha256:…`; commas or spaces
    between). A canary's answer is `unknown`, saying so.
  - **roll's own tokens** are neither tried nor looked up. Every roll-prefixed credential (`rlt_`,
    `rlo_` and every other roll prefix, decoys included) gets one answer: `unknown`, "a roll token:
    roll revokes it when it lands". A roll token pushed to roll code is revoked when it lands
    anyway (roll-access's `revoke_leaked`), so a lookup would add nothing. And with one answer for
    all, nothing tells a decoy ("Decoys") from a real token. Nothing is kept or audited for them.

  Google API keys, private keys and database URLs aren't checked.
- **The answer** is `live` (accepted), `invalid` (refused: revoked, deleted or never real) or
  `unknown` (not tried, a canary, a redirect, a rate limit, or an answer that says neither; `why`
  says which), plus the account id where it's known. A Stripe restricted key that isn't allowed to
  read the balance (403) still authenticated, so it's live. With live AWS checks on, a key id whose
  found secret doesn't sign for it (`SignatureDoesNotMatch`) is unknown, not invalid.
- **The rules.** Hosts are fixed in `crates/roll-secrets/src/validity.rs`, never configured. The
  request goes through rolld's guarded client (public addresses only, no redirects, a 15-second
  timeout, at most 64 KiB of the answer read) and carries the credential and the headers its API
  needs (`Accept`, Anthropic's `anthropic-version`), nothing else. Each credential is checked once
  per fingerprint: the answer is kept a day (an `unknown` one an hour), per project, and a project
  gets at most 100 checks an hour. A check is claimed in a write first, so two callers or two nodes
  never ask twice; the request goes out after that write, outside any transaction, and the answer
  is stored with its `secrets.validity` audit row (kind, fingerprint, result and account) in
  another. An AWS account read offline and a roll token's answer ask nobody and aren't kept. The value is never stored,
  logged, audited or put in an error.
- **Where it shows.** On a change, roll code asks in background work after it finds the
  credentials (only those kinds, only on the repo's own changes, never a fork's, which would make
  the notice an oracle for anyone's key; only when one of the projects with the repo on its canvas
  that may reach it has the checks on), and the `secret_unstored` notice says what came back once it has:
  a live one ranks first and reads `adds what looks like an AWS access key at deploy.py:2 (live: its
  provider accepted it, account 123456789012), which roll secrets doesn't hold: rotate it, then
  store it as …`; a refused one says `(revoked or invalid, its provider said)`. The notice carries
  `validity: {fingerprint, result, account?, checked_at?, rotator?}`, and the change page marks a
  live one. An AWS key's notice names its account: `(account 123456789012, not tried)`.
  `GET …/unstored/{fingerprint}` answers the kept result, and `roll secrets scan` prints it
  (below).
- **Rotating it.** When the credential is live and roll has a rotator for its kind, the answer's
  `rotator` names it and the change page links to where it's set up: `aws-iam` (roll secrets
  rotating an IAM user's keys, "AWS" above; only with live AWS checks on) and `github-app` (a project's GitHub App tokens instead
  of a personal token, "GitHub App tokens"). Nothing is rotated for you.
- **Tests.** Fake providers only:
  - `validity_checks_ask_each_provider_once_and_only_when_an_admin_turned_them_on`
    (`tests/api.rs`): off asks nobody; only an admin turns it on; live, invalid and a redirect's
    unknown; an AWS key's account read with no request; every roll token, a decoy too, with one
    answer, byte for byte but for its fingerprint; a found decoy neither kept nor audited; one request each, carrying only the credential; the cache;
    the audit rows without a value.
  - `an_aws_key_is_tried_only_when_the_operator_allows_and_a_canary_never`: with live AWS on, a
    canary account's key and an operator-listed fingerprint ask nobody, and an allowed key is signed
    with its pair.
  - `a_credential_that_still_works_ranks_first_and_says_live` (roll code's notice).
  - `a_redirect_is_answered_never_followed` (rolld's guarded client).
  - Unit tests: the key id's account, SigV4 and pairing.

  No test calls a real provider.

#### Keys a change starts reading

The same pass over the lines a change adds also picks out the environment variables they read, by
their usual spellings (`process.env.X`, `process.env["X"]`, `import.meta.env.X`, `os.environ["X"]`,
`os.getenv("X")`, `env::var("X")`, `os.Getenv("X")`, `ENV["X"]`, `System.getenv("X")`; upper-case
names, and not the ones platforms set themselves such as `PATH`, `PORT` or `GITHUB_*`). Each one a
standard environment of the repository's project doesn't define (set in any folder, or reaching its
root through an import or its base) becomes a `secret_missing` notice on the change: "reads
SENTRY_DSN, which isn't set in every roll secrets environment". It names the key only, never the
environments, and only on a change of the repo's own (`trusted`) in a repo that isn't public: whoever
can read a change could otherwise guess names in a diff to learn what roll secrets holds. A notice
never blocks a landing, since
a variable can come from elsewhere: it's there so the key is added before the code that needs it
ships. Both carry the `key` (a `secret_leak` blocker its `environments` too, which its author could only
know by holding the value), and the change page links straight to that key in the project that has the repo
on its canvas ("Rotate STRIPE_KEY in roll secrets", "Add SENTRY_DSN in roll secrets").

#### Before a commit: `roll secrets scan`

The same check runs on a laptop, before anything is pushed: `roll secrets scan [PATH…]` walks
files (skipping `.git`, `node_modules`, `target`, binaries and files over 1 MiB) and `--staged`
reads exactly what `git commit` would record. The CLI takes each line's candidates (runs of token
characters, the trimmed line, the right-hand side of `KEY=VALUE`), and `POST …/leaks
{candidates}` (at most 20,000 a call) answers which are the project's values, by fingerprint: the
key, environment and folder, never the value. It prints `file:line KEY (environment)` and exits
non-zero when it found one, so it works as a hook:

```
# .git/hooks/pre-commit
exec roll secrets scan --staged
```

A scan only names values its caller may reveal, and among personal values only the caller's own:
otherwise it would confirm guesses at values the caller can't read. Each scan is audited (`secrets.scan`, the keys it found).

It also lists credentials the project doesn't hold ("Credentials roll doesn't hold" above: the same
detectors, placeholder rule and `.roll/secrets-allow`, read from the working tree's top), as
`file:line  an AWS access key, not in roll secrets: roll secrets scan --store AWS_KEY=deploy.ts:2
[sha256:…]` (`--json`: `{file, line, unstored: true, kind, fingerprint, suggested_key, validity?}`).
When the project has validity checks on ("Is it live?" above), the scan asks about the kinds a
provider can check (`POST …/validity`; nothing is sent while they're off) and a live one is listed
first: `config.ts:4  a GitHub token LIVE, account octocat; rotate it (or use a GitHub App's
short-lived tokens: roll secrets github-apps add), not in roll secrets: …`; a refused one says
`(revoked or invalid)`, an AWS key `(account 123456789012, not tried)`. A plain
scan only reports them; `--staged` refuses the commit unless `--allow-unstored`. To move one in:

```
$ roll secrets scan --store deploy.ts:2            # or --store AWS_KEY=deploy.ts:2 to name it
Stored an AWS access key from deploy.ts:2 as AWS_KEY in production:/
Replace it with process.env.AWS_KEY (roll run puts AWS_KEY in the environment), and rotate it if it was ever pushed
```

The value is read from the file, never typed or pasted, and goes in one change to the folder of
`-e`/`roll secrets setup`; a key that's already there is refused, never overwritten.

#### On the git server: a pre-receive hook

A pre-commit hook is each developer's to skip. On the server that takes the push (GitHub
Enterprise Server, self-managed GitLab, plain git over SSH), `roll secrets scan --pre-receive`
refuses any push whose new commits add a value of the project, whoever pushes it:

- **What it reads.** git's `old new ref` lines on stdin. The pushed objects are still in git's
  quarantine (`GIT_QUARANTINE_PATH`, `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`),
  and the git the hook runs reads them from there. Only commits no branch or tag reaches are read
  (`git log -p --cc -U0 <new…> --not --branches --tags`): a new branch's own commits, an update's
  new ones, nothing for a deletion. Only branches and tags count as checked, because only pushes
  make them: a fork's pull request at `refs/pull/<n>/head` (GitHub Enterprise Server), a merge
  request at `refs/merge-requests/<n>/head` (GitLab) or `refs/keep-around/*` never went through
  the hook, so merging one (the web UI's merge runs pre-receive too) reads its commits. Branches
  and tags from before the hook was installed weren't checked either: scan them once with
  `roll secrets scan` in a clone. A merge's lines count only when they're new against every
  parent; a side's lines were checked in that side's commits.
- **What it asks.** Each added line's candidates, cut as `roll secrets scan` cuts them, of 16
  characters or more, go to `POST …/scan` (below), 20,000 at a time, with the pusher and the refs
  (below). Lines are read whole up to 8 MiB (a minified bundle with a key inlined is one line); a
  longer one makes the scan incomplete, as reading more than 256 MiB of patches or keeping more
  than 32 MiB of candidates does.
- **What it says.** Each value found as `file:line  a value of <environment> in <commit>` (with
  the key's name, `KEY (environment)`, only for a token that may also `read` there), never the
  value, and it exits 1, so the push is refused.
- **A time budget.** `--budget` (default `4s`, inside GitHub Enterprise Server's 5 s). A scan that
  can't finish (the budget runs out, the push is bigger than it reads, roll doesn't answer) fails
  closed: the push is refused and the hook says why. `--fail-open` lets such a push through with
  a warning instead. A value it found is refused either way. A spent scan budget (below: this
  pusher's share of the token's, the token's, or the project's) refuses only the push that spends it, and the hook
  prints which budget and when it has room again (`scan budget spent: at most 200000 candidates
  tried a minute (token:…'s budget for pusher alice) …; it has room again in 40 s`), so it's told
  apart from roll being down.
- **Who pushed.** Each call names the pusher as the git server tells its hooks:
  `GITHUB_USER_LOGIN` (GitHub Enterprise Server), `GL_USERNAME` (GitLab), `GITEA_PUSHER_NAME`
  (Gitea, Forgejo) or `REMOTE_USER` (git over HTTP), and the refs pushed. Both go in the audit
  row as text, always as the hook's word (`… by alice (as token:… says) to refs/heads/main`): a
  pusher is a field of the hook's call, and counts for nothing but the break-glass list and its
  share of the token's scan budget below. Never `USER`: on plain git over SSH that's the account git runs
  as (`git`), the same for everyone, so there the push names no pusher, and a break-glass push
  warns that the server doesn't name pushers (only `token:<id>` or `*` can let it through).
- **Break glass.** `git push -o breakglass` (the repo needs `receive.advertisePushOptions true`)
  lets the push through when the project allows it: `roll secrets breakglass alice bob` (pushers'
  logins, each bound to the hook's token that names it), `token:<id>` (every push through that
  hook's token) or `*` (anyone), `off` for no one, which is the default (`PATCH …` `breakglass`,
  audited as `scan.breakglass`; roll secrets' policy can rule it out everywhere with
  `no_breakglass`, "Guardrails"). A login is the pusher as one hook names it, so it's kept as
  `alice@token:<id>`: any token that may scan could name alice, and only the hook's token
  vouches for her. `roll secrets breakglass alice` binds alice to the hook's token that has
  named her in an ordinary scan: a token that may only scan (every rule `scan`, made by an
  admin, not a person's own). A token that may do more (a person's reveal and scan, an admin
  role) could name anyone, so its word binds no bare login. So push once through the hook first:
  a login no hook has named is refused (400), and so is one that several hooks' tokens have
  named, until it's named as `alice@token:<id>`. `alice@token:<id>` is taken once that token's
  hook has named a pusher. The answer, and `roll secrets breakglass`, print each binding with
  its token's name (`alice@token:tok_… (git-hook)`), so a token that isn't the hook stands out.
  "Scan-only" is the token as roll-access has it when it's asked, never as it was when it named
  the pusher: a token's rules and name can change after it scans (`PATCH /v1/access/tokens/{id}`,
  a remembered approval), so `roll secrets breakglass alice` looks up each token that named alice
  now, and roll only remembers which token named whom. A list set before logins were bound keeps
  its bare logins, each counting only through a token that is scan-only at the push and whose
  hook named that login in an earlier scan; `roll secrets breakglass` shows them, and setting the
  same list again binds them. The hook asks roll
  first: roll refuses a pusher the list doesn't name through this token (403, audited), and records the push as
  `secrets.scan.breakglass` with the pusher and refs before anything is read. It's still scanned,
  and the keys it found go in the same log. What it lets through is leaked: the value is in the
  server's history and every clone, so roll reports it ("When a value leaks"): `secret.leaked`
  with `via: "breakglass"`, the pusher and the refs as the hook (`hook`, its token) said them, and on Health until
  rotated. Like a reported leak, it rotates only where the hook's token may `write` (under
  `leaks.rotate = managed`, or a change request where approvals are needed): a scan-only token
  rotates nothing, so the leak waits on Health for a writer. A token that may only scan can't
  force a rotation by claiming a break-glass push. When roll can't be reached (no answer, a 5xx, the
  budget gone), the push is refused: break glass never passes unrecorded. Only
  `--breakglass-unrecorded` on the hook's command line lets such a push through, saying it went
  unrecorded; set it only where the git server's own log names pushers.
- **Its token.** `roll secrets -p <project> tokens create pre-receive --scan-only` (or the
  dashboard's Access → New token → Scan-only, which labels such tokens `scan-only`) makes a token
  that has only `scan`, in every environment unless `--for-env` names some. It can't read a name
  or reveal a value. Give the hook `ROLL_API_URL`, `ROLL_TOKEN` and `ROLL_PROJECT` (the project's
  `prj_…` id: a scan-only token can't look a name up).

Setting it up:

```
# Plain git: hooks/pre-receive in the bare repository (chmod +x)
#!/bin/sh
export ROLL_API_URL=https://roll.example ROLL_TOKEN=rlt_… ROLL_PROJECT=prj_…
exec roll secrets scan --pre-receive
```

- **GitHub Enterprise Server.** A site admin adds the script above to a repository holding
  pre-receive hooks, with `roll` in the hook's environment (an environment tarball with the
  binary), and enables it for an organization or repository (Site admin, Hooks). The hook has
  5 seconds, so keep `--budget` at 4s or below.
- **Self-managed GitLab.** Put the script in Gitaly's global server hooks directory
  (`custom_hooks_dir`'s `pre-receive.d/`) for every repository, or set it on one repository with
  `gitaly hooks set` (GitLab's "Server hooks").
- **A Windows git server** (Git for Windows behind OpenSSH or IIS): git runs hooks with its own
  `sh`, so the script above works as it is, with `roll.exe` on that `sh`'s `PATH` (no `chmod`).
  The quarantine variables are git's own and only git reads them, so Windows paths in them change
  nothing for roll.
- **Plain git.** `hooks/pre-receive` in the bare repository, as above.

GitHub.com and GitLab.com don't run custom pre-receive hooks, so nothing there refuses a push.
On GitHub.com roll code's GitHub App checks each push after it lands on GitHub (below), the
GitHub Action's `scan: true` checks each pull request ("GitHub Actions" above), and roll code's
own repos block a value at landing. GitLab.com has only the Action's equivalent in a pipeline.

#### On GitHub.com: roll code's GitHub App

A repository connected to roll code through its GitHub App ("Connected repositories" in
docs/code/architecture.md), and on the canvas of a project roll secrets trusts for it, gets each
push checked: **after the push, reported, rotated and a failing check**. It's not a block: GitHub
has the commit before roll hears of it, so a value found is a leak.

- **What it reads.** GitHub's `push` webhook, verified and recorded before it's acknowledged, as
  every GitHub delivery is (docs/code/cluster.md, "GitHub webhooks"). Once the push's commits are
  in roll, its check goes into roll code's one delivery queue and runs on the repo's owner, never
  inside the webhook's request. It reads the commits the push brought (those `after` reaches and
  neither `before` nor, for any branch but the default, the default branch reaches), each one's
  lines new against every parent, and, for a branch other than the default, everything the branch
  adds since its merge base: the check stays failing while the branch still adds a value, so a
  clean commit on top doesn't hide it. Lines are cut into candidates as `roll secrets scan` cuts
  them.
  - **The merge base** is the newest commit the branch shares with the default branch, as
    `git merge-base` and GitHub's three-dot compare take it. After merging the default branch,
    that's what it merged.
  - **Why it changed (2026-12-12).** It used to be the first commit on the branch's first-parent
    chain that the default branch had. A merge's first parent is the branch itself, so that walk
    went back to where the branch was first cut and counted everything the default branch did
    since as the branch's. A long branch that merged main ran out of candidates in main's own
    files ("Read 0 new commits and the branch since it left the default branch … past 20000
    candidates") and failed without having found anything.
  - **No merge base.** A branch whose walk back passes 5,000 of its own commits (ones the default
    branch doesn't have) before it meets the default branch is named as unread, never read whole:
    merging the default branch into it fixes that. A branch that shares no history with the
    default branch at all (an orphan branch, `git checkout --orphan`) has no "since": everything
    its tree holds is its own and read (a diff against the empty tree, within the same bounds), so
    a later clean push still fails while it holds a value, and its summary says it shares no
    history with the default branch. An unrelated history longer than the walk is unread the same
    way (merging doesn't help it).
- **Bounds.** At most 1,000 commits, 256 MiB read, files up to 64 MiB, lines up to 8 MiB and
  20,000 candidates a push (one scan). What isn't read is named in the check run and the check
  fails ("Couldn't read all of this push"): never passed unread. Binary files aren't text and
  aren't read, as in the pre-receive hook.
- **Who asks.** The App's installation is a scanner of each project: `scan` only, decided in
  process by roll secrets (no token is made), so it's `POST …/scan`'s check: whole candidates of 16
  characters or more with fair entropy, never a sensitive or personal value, and its limits (its
  principal, `github:<installation>:<owner>/<repo>`, is one per installation and repo, since an
  installation spans tenants). Each call is audited as `secrets.scan` with the pusher's GitHub
  login and the ref.
- **On a match.** A `secret.leaked` row in the project holding the value, as a change's
  `secret_leak` is ("When a value leaks"): with `leaks.rotate = managed` its managed keys rotate at
  once. The commit gets a check run, `roll secrets`, that fails and lists each place as
  `` `file:line` KEY (environment) in <commit> ``, never the value (the pusher holds it). Make it a
  required status check in the branch's protection rules and a pull request carrying the value
  can't merge until a push takes it out of the branch; the value stays in GitHub's history, so
  rotate what wasn't rotated.
- **Only the repository's own pushes.** Branches of the installed repository itself: a fork's
  pull request comes as GitHub's `pull_request`, never a push, and is the Action's to check. Tags
  and roll's own mirror pushes (landings, which roll's blockers checked) aren't read; a push
  missed while roll was down is read when roll compares GitHub's branches with its own.
- **roll's own tokens, on every connected repository.** A push to a repository no project roll
  secrets trusts for it stands for is read the same way and within the same bounds, but only for
  roll's own tokens (`rlt_…` and the other prefixes of docs/permissions.md, "Leaked tokens"): each
  live one is revoked, as one that lands in roll code is. It gets no check run (there's no
  project's value to fail it on). On a project's repository the scan above revokes them.

**The `scan` right.** `POST …/scan` answers whether whole candidates are values of the project,
and in which environment (`{index, environment}`; the key and folder too, `{index, key,
environment, path}`, only where the token may also `read`), never a value and never a near miss. It's its own
action in roll's permission model (docs/permissions.md), apart from `read` and `reveal`, so the
server's token can't read production even if it leaks. What stops it from being an oracle:

- only candidates of at least 16 characters, with two kinds of character and 3 bits of entropy a
  character, are tried; anything shorter or plainer never matches, so a guess at a PIN, a word or
  a short password isn't confirmed;
- the same floor holds for each part of a candidate that someone who knows its shape wouldn't
  know: a URL's password (or its user, with no password), its query's secret-named values
  (`key`, `token`, `sig`…) or else its last path segment, the values of a `k=v;k=v` list, the
  right side of `user:…` or `name=…`, and each word of text with spaces. A match is a candidate
  equal to a whole value, so this is the value's own floor: `postgres://app:hunter2@db:5432/shop`
  is never tried, however long the text around the password, and a guess wrapped in a known
  connection string isn't confirmed. Such a value is still found by `roll secrets scan`, by a
  token that may read it, and by roll code;
- sensitive keys and personal values never match (as with `POST …/leaks`);
- a budget per token, across every pusher its hook names: at most 600 calls and 400,000
  candidates tried a minute, and 2,000,000 an hour. Inside it, each pusher (as the hook names
  them; calls naming none share one) has a share: 60 calls and 200,000 candidates a minute, and
  1,000,000 an hour, half the token's, so one push or one pusher can't spend everyone else's (a
  hook serving a whole organization's git server has one token), and pushers made up per call buy
  nothing past the token's own. And the project's, across every token, 2,000,000 a minute and
  10,000,000 an hour. Past a budget the call is a 429 naming the
  budget and when it has room again (audited), and counts nothing, so a retry isn't refused for
  longer. Counted in the database every node shares; roll code's GitHub App's scans are each
  installation's and repo's own;
- every call is audited (`secrets.scan`, the number of candidates and the keys found, never a
  candidate), and a finding is the feed's `scan.finding`.

`POST …/leaks` is unchanged: it still needs `read`, and only names values the caller may reveal.

### Using a key without seeing it

An agent's sandbox or a fork's preview can call an outside API (Stripe's test API, say) with a key
it never holds, as Infisical's Agent Vault, Akeyless's SecretlessAI and 1Password Environments' MCP
do. Its environment has a **placeholder** where the value would be. The sandbox's egress proxy
(roll previews', roll apps' or the agents sandbox's) swaps the placeholder for the value, and only
in requests to the hosts the key is bound to. Those proxies are their products'. roll secrets holds
the binding, issues placeholders, decides each swap and audits it, and ships the filter they embed
(`roll_secrets::proxy`).

- **Binding a key to hosts.** `PUT …/secrets/{key}/hosts?path=` with `{hosts, header?, query?,
  untrusted?}` binds a shared key of the environment's own folder (not one it imports or inherits, not a personal
  value). It's an admin write, audited as `secrets.hosts`; `DELETE` takes the binding off, and
  every placeholder of the key stops working at its next use. Deleting the key drops its binding.
  The key's record (`GET …/secrets/{key}`) shows it as `hosts`.
  - `hosts`: 1 to 16 hostnames (`api.stripe.com`), or one-label wildcards (`*.stripe.com` matches
    `api.stripe.com`, not `stripe.com` or `a.b.stripe.com`). Never `*`, an IP address or a port, and
    never a wildcard directly under a name on the Public Suffix List (bundled as
    `crates/roll-secrets/assets/public_suffix_list.dat`, read at compile time). Its private section
    is where anyone can register a name (`*.supabase.co`, `*.vercel.app`, `*.workers.dev`,
    `*.github.io`), and its ICANN section is registries' (`*.com`, `*.co.uk`): a prompt-injected
    sandbox could send the key to a subdomain of its own. Bind the exact host there
    (`myproject.supabase.co`); a wildcard under someone's own name there (`*.shop.vercel.app`) is
    fine. Matched case-insensitively, without the request's port or a final dot.
  - Placement: where the placeholder goes, so the code holding it can't pick a header the host
    echoes. `header: "Authorization: Bearer {}"` (or `"X-Api-Key: {}"`, `{}` exactly once) swaps it
    only in that header, written exactly as the template says; `query: "api_key"` only as that query
    parameter's whole value (its `%XX` escapes decoded). A key sent as a Basic credential's password
    (Twilio, Stripe's Basic mode) binds the decoded credential, user included:
    `header: "Authorization: Basic AC123:{}"`. Not both. `Host`, `Content-Length`, `Transfer-Encoding` and
    `Connection` can't be templates. A placeholder anywhere else blocks the request. The dashboard's
    binding form (a key's menu, "Bind to hosts…") and `roll secrets bind KEY --host api.stripe.com`
    default to `Authorization: Bearer {}` (`--header` or `--query` for another).
  - A binding with neither (made before a placement was required) stays valid for trusted readers,
    whose placeholder may ride in any request header (never the query). Health lists it
    (`unplaced`: "a placeholder for STRIPE_KEY may ride in any header"), and an untrusted
    consumer's swap through it is refused (`PlacementRequired`). Binding it again with a placement
    fixes both.
  - `untrusted: true` lets a **sensitive** key's placeholder reach readers that couldn't read its
    value themselves: untrusted code (a fork's preview, a sandbox) and people's tokens. It needs a
    placement (else 400 `placement_required`). Off (the
    default), only roll's trusted runtimes get a placeholder for a sensitive key, and everyone else
    has it withheld, as without placeholders. The binding's audit row says "untrusted consumers
    too".
  - A dynamic link's key can't be bound: its value is a lease's, issued per read. Nor can a key
    whose value holds a `${…}` reference (see below).
- **Placeholders.** A resolve that asks for them (`POST …/resolve` with `"placeholders": true`, or
  in process `Secrets::values_with_placeholders`; another product's reference through
  `ResourceRef::with_placeholders()`) gets, for each key with `hosts`, a placeholder instead of the
  value, and the key in `placeholders: [{key, id, hosts, expires_at}]`. Keys without `hosts` are
  unchanged: an untrusted consumer still gets unprotected, non-sensitive values only.
  - **Only a literal value.** A placeholder stands for the key's own stored value (or its link's),
    never resolved. A key whose value is or holds a reference gets none: it's left out with a
    problem ("holds a ${…} reference"), and a swap refuses a key that has come to hold one since.
    Otherwise a writer with no reveal could point a bound key at `${OTHER_SENSITIVE}` and send that
    value to the bound host.
  - **Never through a reference.** The other way round: in a read for placeholders, a key whose
    value references a bound key (`AUTH="Bearer ${STRIPE_KEY}"`, directly or through other keys)
    never resolves to the bound key's value. It's left out with a problem naming both ("references
    STRIPE_KEY, which is bound to hosts: bind AUTH to them too, or reference it differently"), and a
    resource's reference to it (`ResourceRef::with_placeholders()`) is refused the same way.
    Otherwise anyone who may write AUTH would get STRIPE_KEY's value to code that holds only its
    placeholder. Bind the key the code sends (here AUTH, holding the literal value), or have the code
    build the header from STRIPE_KEY's placeholder.
  - **Bound keys withheld.** A read that can't take placeholders but mustn't hand out a bound key
    (`Secrets::values_without_bound`: roll apps' closed environment when whoever closed it can no
    longer reveal there, or no one did) leaves every bound key out before anything of it is
    decrypted or audited, and a key referencing one as above.
  - **The maker.** An in-process consumer (`sandbox:…`, `preview:…`) runs for someone, so it names
    them: `Ask { maker }` in process, `"maker"` over HTTP. That's #440's `secrets_by` for a sandbox,
    and the rule's writer for a preview. The maker is a person (`usr_…`), a token (`token:…`) or the
    operator, and must reveal the folder when the placeholders are issued (else 403
    `maker_unreachable`: they can no longer reveal there, or sign in; a preview resolves without
    placeholders on it, and surfaces any other 403). Each swap asks again (below) and refuses with
    `proxy::Refusal::MakerUnreachable`. A resolve by a token or a person over HTTP is its own maker; a product's resource
    stands for itself on its project's canvas (`ResourceRef`).
  - A placeholder is `rlph_`, 34 random characters and a 6-character checksum
    (`roll_auth::credentials::new_secret`, one of `SECRET_PREFIXES`): roll's guard refuses it where
    people read (roll code's files, comments, an agent's message), and a leaked one found by roll
    code's landings or GitHub's secret scanning is revoked (`Access::on_leaked("rlph_")`).
  - It's random, never derived from the value, and stored only as its SHA-256, bound to (project,
    environment, folder, key, consumer, who asked, expiry). Its record's id is `phd_…`.
  - It lives `placeholder_minutes` (default 1,440, at most 30 days); asking again issues new ones.
  - A resolve audits the keys it answered as placeholders (`…, 2 as placeholders`).
  - A workload identity's login can't ask for placeholders: what it may do ends with its token,
    which the placeholder would outlive.
- **Sensitive keys through a placeholder: only by the binding's opt-in.** A sensitive key promises
  that no person or token reads its value back, and that only roll's own runtimes get it. Through a
  placeholder the code in the sandbox never holds the value: only roll's proxy does, and only to
  send it to a host an admin bound. But untrusted code still gets the key's *use* against that host,
  where before it got nothing. So that's a separate decision per key, `untrusted: true` on the
  binding (an admin's, audited), not a default. A protected environment never reaches an untrusted
  consumer, placeholder or not: a placeholder would act as production against the host.
- **Swapping (`Secrets::substitute`).** In process only, behind the `proxy::Substitute` trait: no
  HTTP route trades a placeholder for its value, since holding a placeholder must never be enough
  to read the value. The proxy passes the placeholder, the consumer it serves (its interception
  CA's `consumer`: `apps:<project>/<env>`, `preview:pv-…`, `sandbox:…`; never one the request
  names), the host it connects to (the name it verified TLS for, never one a client wrote in a
  header), and where the placeholder is (`proxy::Position`: a header's name and value, or a query
  parameter's). Each call checks again:
  - the placeholder was issued to that consumer, first, before anything else about it is said
    (else `WrongConsumer`, an alert, below): every tenant has a proxy now (roll apps' closed
    environments, previews), and many bind the same hosts, so a placeholder leaked in a log line or
    an error page would otherwise swap in someone else's;
  - the placeholder is live (not expired, revoked or ended with its consumer);
  - whoever asked for it still may: the token still exists and may still reveal there, the person
    can still sign in and still owns the project, a product's resource is still on a canvas that
    stands for it;
  - its maker, for an in-process consumer, still reaches the project (`maker_reaches`) and may still
    reveal there, read as the consumer is (untrusted narrowing included): a person who loses the
    project, or a token revoked or narrowed, stops every swap of what they made;
  - the environment still exists, isn't frozen (an incident's cut-off), and isn't protected for an
    untrusted consumer;
  - the key still exists and is still bound, and whoever bound it (`set_by`, `Caller::made_by`) may
    still `admin` its folder: a member demoted or removed stops every swap through their binding
    (`Refusal::MakerUnreachable`), which still counts as one everywhere else (a read gets a placeholder, never the value) until an
    admin binds the key again or takes the binding off;
  - the host and the place match its binding, which names a placement for an untrusted consumer; a
    sensitive key's binding still opts in, for a reader that couldn't read it; the value holds no
    reference.

  It answers a `proxy::Swap`: the value, the key and the placeholder's record (`phd_…`), which the
  response's scrub names.

  Then the key's own value is read as stored, never resolved. Nothing
  is cached, so a revocation, a binding taken off, or a freeze stops the next request. A rotation
  needs no new placeholder: the placeholder names the key, not the value.
- **Audit.** Each (placeholder, host) is audited once a minute at most, as `secrets.substitute`
  with a count (`substituted STRIPE_KEY for api.stripe.com 12 times for sandbox:sbx_1`). The first
  use is recorded at once; a count left when traffic stops is written by the sweeper. A wrong host
  is refused with `WrongHost` and an alert, which is likely an exfiltration attempt: a
  `secrets.alert` row and the environment's notify URL. That's once a minute per placeholder,
  whatever the host, with a count and up to five of the hosts (`… and others`), so a loop over random
  hosts is one row and one notice a minute, not one per host. Another consumer's proxy is refused
  with `WrongConsumer` and an alert the same way (`placeholder_consumer`: "placeholder phd_… of
  STRIPE_KEY, issued to sandbox:sbx_1, was sent through the proxy of apps:prj_2/production…:
  likely a leaked placeholder"), once a minute per placeholder with up to five of the consumers.
  The placeholder keeps working for its bound hosts through its own consumer's proxy: off it it's
  useless, and the alert says who to look at. An expired, revoked or unknown placeholder is refused
  quietly.
- **Ending.** A placeholder ends as a lease does: when it expires, with `DELETE …/placeholders/{id}`
  (`roll secrets placeholders revoke ID`; found by its id, however many newer ones the list's
  1,000 hold), and with its consumer. `Secrets::end_consumer(consumer)`
  (or `DELETE …/placeholders?consumer=`, `roll secrets placeholders end --consumer C`)
  ends every placeholder issued to it, when a sandbox stops or a preview is torn down
  (`end_consumer` ends its interception CAs too). A preview's
  ephemeral environment going ends its placeholders too, and so does the project going.
  `GET …/placeholders` (`roll secrets placeholders ls`) lists them (never the placeholder itself). Each placeholder records the
  secret it stands for, so **Reach** lists the live ones of a folder's keys (or one key's) wherever
  they were resolved (here, a folder importing it, an environment based on it), and an incident's
  **cut-off** ends them in its transaction, freeze or not (`"placeholders": false` keeps them).
- **The filter (`roll_secrets::proxy::filter(req, consumer, with, limits)`).** No I/O. It takes the
  request's host, path, headers and query and the consumer the proxy serves, finds every `rlph_` in
  them and swaps each through `Substitute` as that consumer, all or nothing:
  - it swaps only in headers and the query, never in the path or the body (the body isn't passed
    in);
  - the swap goes only to the request's host. A proxy calls the filter per request, so a redirect
    or a second host is checked again;
  - anything starting `rlph_` that doesn't swap (unknown, malformed, refused, or in the path) is
    left as it is, and the request is refused (`Blocked`), so the proxy doesn't send it;
  - it finds a placeholder inside a `Basic` credential the client encoded (`Authorization: Basic
    base64(user:rlph_…)`): decoded (no more bytes than the header's), swapped, and encoded again;
    the binding's template is matched against the decoded `Basic user:rlph_…`, a value with a `:`
    is refused in the user, and the scrub also looks for the credential as sent. And through a
    query value's `%XX` escapes (`key=%72lph_…`): only the placeholder's bytes are rewritten, as
    the value percent-encoded, the rest of the parameter as it was (a `+` stays a `+`);
  - a value with CR, LF or NUL is refused in a header; a query value is percent-encoded;
  - it's bounded: 64 KiB of headers, 16 KiB of query, 8 KiB of path, 16 placeholders and 16 KiB
    per value (`Limits`), or the request is refused before anything is asked;
  - its errors say where and why, never the value or the placeholder;
  - a request it swapped into asks for `Accept-Encoding: identity` (any other `Accept-Encoding` is
    dropped), so its response can be scrubbed as it arrives;
  - it answers the request's `proxy::Scrub` (below), empty when nothing was swapped.
- **The response scrub (`roll_secrets::proxy::Scrub`).** No I/O. A bound host that echoes what it's
  sent (a request id, a debug endpoint) would hand the value back to the code that never held it.
  - It holds the forms of each value swapped into the request: as is, base64 (standard and URL-safe,
    padded or not), percent-encoded (upper and lower case hex), and inside a JSON string: serde's
    escapes (`"`, `\`, control characters), that with `/` as `\/` (PHP's `json_encode` default), and
    that with `<`, `>`, `&`, U+2028 and U+2029 as `\u003c`… (Go's `encoding/json`), .NET's
    `System.Text.Json` default (`"`, `&`, `'`, `+`, `<`, `>`, `` ` `` and everything past ASCII as
    `\u002B`…, upper case hex), and Python's `json.dumps` (everything past ASCII as `\u00e9`…); and
    standard base64 with PHP's `\/` and .NET's `\u002B`. Each only where it differs from the others,
    16 at most. A value under 8 bytes isn't looked for: it would match ordinary bytes,
    and every match ends the placeholder.
  - `headers(&HeaderMap)` looks at each response header's name and value; `chunk(&[u8])` at the body
    as it arrives, carrying the last (longest form − 1) bytes over, so a value split between two
    reads is still found. Each answers `Err(Echoed { key, host, placeholder })`, the key, the host
    and the placeholder's record, never the value or the placeholder, and keeps answering it.
  - The forms live in memory only: `Debug` shows none, and they're wiped on drop. It's bounded by the
    filter's limits (16 placeholders, 16 KiB per value; ten forms per value at most, none over six
    times its length), and a response costs one pass per form over its bytes.
  - `Secrets::echoed(placeholder, host)` (in process only; no HTTP route) ends the placeholder (a
    host that echoes once will again) and records a `secrets.alert` row ("api.example.com echoed
    STRIPE_KEY back…") with a notice to the environment's notify URL (`placeholder_echo`). As any
    placeholder ending does, it then ends the consumer's interception CAs that name a host it no
    longer has.
- **Not covered.** A host that transforms the value before echoing it (hashes it, splits it across
  fields, encrypts it), or one that echoes it compressed when asked not to (the proxy refuses those):
  placement is what keeps the code from choosing an echoing header in the first place. A placeholder
  inside Basic auth (base64) or a signed request (AWS SigV4) can't be swapped: use a bearer header.
  Bodies are never rewritten.

### Using a key without seeing it: the proxy's contract

A sandbox or a fork's preview holds `rlph_` placeholders instead of the values of keys bound to
hosts ("Using a key without seeing it": host bindings, placeholders, `Secrets::substitute` and
`roll_secrets::proxy::filter`). Its egress proxy swaps them, and to see a request's headers it has
to terminate TLS. roll secrets gives it a CA for that, which can vouch for nothing but the hosts
the consumer's keys are bound to. The proxies are their products' (roll previews, roll apps, the
agents' sandboxes). Each one does exactly this:

1. **Ask for the CA.** `Secrets::intercept_ca(consumer, ttl)` in process, with the consumer as its
   placeholders name it (`sandbox:sbx_1`, `apps:service:svc_1 (untrusted)`). There's no HTTP route,
   and none returns the key. The proxy passes only the consumer: roll secrets reads the hosts from
   the bindings of the keys that consumer holds live placeholders for (`intercept::BoundHosts`,
   which placeholders answers from its tables). A consumer with none gets `Error::NotFound`.
   The answer is `InterceptCa { id, cert_pem, key, hosts, expires_at }`:
   - The CA is self-signed, one per consumer, made for this call. It isn't signed by the project's
     CA: the container trusts this one certificate, so its own constraints are all it can vouch
     for. A project root would make the container trust every certificate the root signs, for every
     consumer's hosts.
   - It lives a day (`intercept::DEFAULT_TTL`); `ttl` can shorten it, to 5 minutes at least, and
     nothing lengthens it (`MAX_TTL`). Asking again mints a new key and certificate. Earlier ones
     stay valid until they expire, so a container that hasn't reloaded keeps working.
   - **Keep it while `Secrets::intercept_ca_live(id)` says so, and ask again when it doesn't.** A
     CA stays live until its hosts change, it nears its end (the last eighth of its life: 3 hours
     of a day's CA), or its consumer ends. Its hosts change when the consumer is bound to a host
     the CA doesn't name (a placeholder issued for another key, a binding widened): the CA is
     then stale, still standing for the hosts it names (step 3) but no longer live. Or the
     consumer loses a host the CA names, and the CA ends (see Ending). Don't re-mint on a timer:
     each new CA restarts what trusts it. `intercept_ca_live` is one row read; the bindings are
     read again only when the CA's last check is a minute old, one of the placeholders its hosts
     come from has ended since, or a write that couldn't name its consumers (a key or
     environment deleted, a member's rights changed) marked it.
   - Its name constraints are critical. They permit DNS names for the bound hosts only: an exact
     binding (`api.stripe.com`) is permitted with its subdomains excluded (`.api.stripe.com`)
     unless another binding sits under it, and a wildcard binding (`*.stripe.com`) permits the
     subtree `.stripe.com` and not `stripe.com` itself. Every IP address is excluded, and email
     addresses are permitted only at the reserved `invalid` domain, so none. A certificate made
     with the stolen key for any other name fails verification at a client that trusts the CA.
     X.509 can't say "one label", so the CA's subtree under a wildcard is deeper than the binding;
     the proxy's own certificates are exact (step 3).
   - Never `*`, a bare suffix (`*.com`) or a wildcard directly under a name on the Public Suffix
     List (`*.co.uk`, `*.github.io`; the list host bindings use): such a binding refuses the whole
     CA, never a narrower one.
   - `key` is held in the proxy's memory only. It redacts itself in `Debug`, is wiped on drop, and
     is never stored, logged or sent. A proxy that restarts asks again and reinstalls (step 2).
   - Audited as `secrets.intercept_ca` in each project the hosts come from: the consumer, that
     project's hosts and the expiry, never the key.
2. **Install `cert_pem` in the consumer's trust store** and nothing else: the system store
   (`/usr/local/share/ca-certificates/` and `update-ca-certificates`), plus `NODE_EXTRA_CA_CERTS`,
   `REQUESTS_CA_BUNDLE`, `SSL_CERT_FILE` and `CURL_CA_BUNDLE` for runtimes that keep their own.
   The key never enters the container.
3. **Terminate TLS only for the bound hosts.** For each connection, take the host the client asked
   for (SNI, or the `CONNECT` target). If `InterceptCa::covers(host)` is false, forward it as a
   `CONNECT` tunnel untouched: no termination, no logging of its bytes. If it covers the host, check
   `Secrets::intercept_ca_stands(id)` (never cached: an ended consumer stops the next connection;
   a stale CA still stands, so a newly bound host doesn't cut the hosts it names before the
   consumer swaps it), then serve `InterceptCa::leaf(host)`, a certificate for the name as bound
   (`InterceptCa::leaf_name`: the host itself, or a wildcard binding's `*.base`, which a client
   matches for one label, never deeper) that lives as long as the CA. Keep leaves by that name, so
   names made up under a wildcard binding cost no new key.
4. **Filter each request** with `roll_secrets::proxy::filter`, which calls `Secrets::substitute`
   for every placeholder. Pass the CA's `consumer` (rolld's `CaInterception` does), never one the
   request or the client names, and the host it terminated TLS for, never the request's `Host`
   header.
   Send nothing that the filter refuses, and send the headers it rewrote as they are (on a swapped
   request it asks for `Accept-Encoding: identity`). Keep the `Scrub` it answers for step 6.
5. **Re-dial upstream with real TLS verification**, against the system's roots (never the
   interception CA, never `insecure`), for the same host, so the consumer can't make the proxy
   trust a server the consumer controls.
6. **Scrub the response** of a request that was swapped into (`Scrub::swapped() > 0`), before any
   of it reaches the consumer:
   - a response with a `Content-Encoding` other than `identity` is refused (the consumer gets a
     502), never inflated;
   - pass its headers to `Scrub::headers`, then each body chunk to `Scrub::chunk` before forwarding
     that chunk;
   - on `Echoed`, stop the response: the consumer gets a 502 if nothing was sent yet, or the
     connection is cut, and none of the remaining bytes. Then call
     `Secrets::echoed(&e.placeholder, &e.host)` (blocking, off the async runtime), which records the
     alert, notifies, and ends the placeholder.

**Ending.** `Secrets::end_intercept_cas(consumer, why)` ends every live CA of the consumer, with a
revocation row (`revoked_at`, `revoked_why`) and a `secrets.intercept_ca.end` audit row.
`Secrets::end_consumer` calls it when the sandbox stops or the preview is torn down. A CA also
ends with its hosts: when the consumer's hosts shrink (one of its placeholders revoked, ended in a
project or cut off, a key's binding cleared or narrowed, its project deleted), every CA of the
consumer that names a host it no longer has ends once that write commits
(`Secrets::recheck_intercept_cas`, reason `<hosts> no longer bound`), and the proxy's next
`intercept_ca` names only the hosts it still has. The same check marks the consumer's other CAs
stale when it gained a host. A write that can't name the consumers (a key or environment deleted,
a member's rights changed) marks their CAs to be checked at their next ask, and a placeholder
expiring makes the next ask after it check too; a binder's rights changing in roll-access calls in
nothing, so any check a minute old is made again. A CA naming a host no longer bound ends at that
check. The proxy then drops the CA and its leaves at its next `intercept_ca_stands`. No CRL is published: a
trust anchor isn't checked against one, and the CA dies with its container or within a day. Rows
go a day after they expire.

### A local copy against the environment

`roll secrets diff --file .env` (`POST …/environments/{env}/diff`) compares a local `.env` or JSON
copy with the folder: the keys the file adds, the ones whose value differs, the same ones, and the
ones it lacks, by fingerprint on the server, never printing a value; it fails when they differ, so
a stale copy shows before it misleads. Values with references and links' values can't be compared
with a copy and are listed apart. Comparing is a way to test a guess, so it needs `reveal` and is
audited (`secrets.compare`).

### Moving from another manager

`roll secrets import` takes a `.env` file or JSON: an object of `KEY: value` (numbers and booleans
as their text) or an array of `{key, value, comment?}`, so a manager's own export imports as it is.
The steps for each manager, with its export command: [Moving from another
manager](secrets/moving-from.md).

Or straight from its API, with your own token in its usual variable, read on your machine (never
through roll's server) and imported as one change:

```
DOPPLER_TOKEN=dp.st…  roll secrets import --from doppler --source shop/prd -e production
VAULT_ADDR=https://vault.example VAULT_TOKEN=hvs…  roll secrets import --from vault --source secret/shop -e production
INFISICAL_TOKEN=…  roll secrets import --from infisical --source <workspace id>/prod/api -e production
DOPPLER_TOKEN=dp.st…  roll secrets import --from doppler --source shop --all-environments --create-environments --dry-run
INFISICAL_TOKEN=…  roll secrets import --from infisical --source <workspace id> --all-environments --recursive --map prod=production
VAULT_ADDR=… VAULT_TOKEN=…  roll secrets import --from vault --source secret/shop --recursive -e production
roll secrets import --from aws --source prod/shop/ -e production      # your aws CLI's profile or SSO
```

- `--recursive` (Vault) walks a KV v2 tree: each secret goes into its own folder under `--path`
  (`secret/shop/db` → `/db`, the secret at the source itself → `--path`), one change per folder;
  a Vault name that can't be a roll folder (letters, digits, `_`, `-`) stops it, naming it, and
  so do more than 500 secrets, 8 levels or 2,000 paths (import in parts). A secret the token can't
  read stops it too, naming it (only a 404 is "nothing there"), so nothing is left out unsaid;
  secrets are read and folders listed only as Vault lists them, so a token with read on `app/*`
  but not on `app` itself works. Answers are read up to 4 MiB.
- `--from aws` reads Secrets Manager through the user's own `aws` CLI (its profiles, SSO and
  roles; `ROLL_AWS_CLI` names another binary): every secret whose name starts with `--source`
  (500 at most). A JSON object's fields come in as keys; any other string as one key named after
  the secret's last segment (`prod/shop/sendgrid-key` → `SENDGRID_KEY`); binary secrets are left
  out, named; JSON `null` fields too. Two secrets that give one key stop it, naming both (import
  them into different folders), and so do more than 500 under the prefix. Values come back on the
  CLI's output, never on a command line.
- Checked against Vault 1.20 (a three-level tree into three folders) and Secrets Manager on
  LocalStack (a JSON secret, a plain one, and one outside the prefix left alone).

Through the manager's own CLI, signed in as you already are there (its profiles, SSO or service
account token), never through roll's server:

```
roll secrets import --from 1password --source Prod -e production             # op: every item of the vault
roll secrets import --from 1password --source "Prod/Main DB" -e production   # one item's fields
roll secrets import --from bitwarden --source <project id> -e production     # bws (BWS_ACCESS_TOKEN)
roll secrets import --from aws-parameter-store --source /prod/shop -e production --sensitive
roll secrets import --from gcp --source my-project/prod- -e production       # gcloud
roll secrets import --from azure --source shop-prod-kv -e production         # az
roll secrets import --from akeyless --source /prod/shop -e production
```

| `--from` | Reads | Keys |
| --- | --- | --- |
| `1password` | `op item list --vault V`, then `op item get ID --reveal` per item | `VAULT`: `ITEM_FIELD` (`Main DB` + `password` → `MAIN_DB_PASSWORD`; a named section adds itself, `MAIN_DB_REPLICA_PORT`). `VAULT/ITEM`: `FIELD`. Words are uppercased, runs of anything else one `_`. Every field with a value comes in, since `op run` and `op inject` reference any field (`op://Prod/Main DB/username`), except notes and one-time passwords; concealed fields are the secret ones. |
| `bitwarden` | `bws secret list PROJECT_ID` | Bitwarden's own keys, as they are; one that isn't a roll key stops it, naming the secret. Two secrets with one key (Bitwarden allows it) stop it. |
| `aws-parameter-store` | `aws ssm get-parameters-by-path --path P --recursive --with-decryption` | The path under `--source` is the folder under `--path` and the last segment the key (`/prod/shop/db/password` → `/db`, `PASSWORD`), one change per folder, as Vault's `--recursive`. A folder segment that can't be a roll folder stops it. SecureStrings are the secret ones. |
| `gcp` | `gcloud secrets list --project P`, then `gcloud secrets versions access latest` per secret | Each secret whose id starts with the prefix, named after the rest of its id (`prod-db-url` under `prod-` → `DB_URL`). One with no version is left out, named; so is a binary one. |
| `azure` | `az keyvault secret list --vault-name V`, then `az keyvault secret show` per secret | `db-url` → `DB_URL`: the azure-key-vault sync's `_` → `-` in reverse (Key Vault's names are case-insensitive, so two can't give one key). Disabled secrets and the ones backing certificates are left out, named. |
| `akeyless` | `akeyless list-items --path P --type static-secret`, then `akeyless get-secret-value` per item | As Parameter Store: folders from the path, the last segment the key (`/prod/shop/api-key` → `API_KEY`). |

- Unless a row says otherwise, a name becomes a key uppercased, any other character `_`, a leading
  digit after a `_`, as `--from aws` does.
- Every one keeps the guarantees above: at most 500 secrets (more stops it: import a narrower
  `--source`); each CLI's answer read up to 16 MiB and killed after 60 s; a secret the CLI can't
  read stops it, naming it and the CLI's error (only the manager's "not found" is nothing there);
  two secrets that give one key stop it, naming both. Everything is read before anything is
  written, so a stopped import writes nothing.
- Names go on the CLI's command line, never values: values come back on its output only, and no
  error or line `roll` prints holds one.
- `--dry-run` (any `--from`) prints the folders and keys it would import, never a value, and
  imports nothing. Then the import is one change per folder, refused or opened as a change request
  where the folder is protected, as any other import.
- `--check` (any `--from`, with `--map`, `--all-environments` and `--recursive` too) checks the copy
  afterwards: it reads the source as the import would and compares each folder with the
  environment through `diff --file`'s comparison (`POST …/diff`: by fingerprint on the server,
  needing `reveal`, audited as `secrets.compare`). It prints the keys missing here, different here
  and only here, by name, never a value, writes nothing, and fails while one is missing or
  different. Keys with references, linked keys and sensitive keys the caller can't read are
  listed as not compared. A Doppler or Infisical environment the project lacks counts its keys as
  missing.
- `--sensitive` (any `--from`) tags what the source keeps secret `sensitive`: Parameter Store's
  SecureStrings and 1Password's concealed fields, and every value of the other managers. It's
  opt-in because sensitive is for good: no person or token reads the key back, `roll run` leaves it
  out, and the tag never comes off ("Sensitive keys").
- Checked against each vendor's documented output only (fakes in
  `crates/roll-cli/tests/secrets.rs` print those shapes), not against real accounts.

`--map dev=development,stg=staging,prd=production` does a whole project: each `<source>/<name>` (a
Doppler config, a Vault path, an Infisical environment) into its roll environment, one change
each, reported per environment. The dashboard's import dialog shows these commands, since a browser
can't call the other manager's API. Doppler's own `DOPPLER_*` keys are left out; numbers and booleans come in as their text. Hosts
come from the managers' own settings (`DOPPLER_API_HOST`, `VAULT_ADDR`, `INFISICAL_API_URL`).

#### Doppler and Infisical: structure, references and comments

Doppler and Infisical come in with their structure, not only their values:

| | Doppler | Infisical |
| --- | --- | --- |
| Reads | `GET /v3/configs/config/secrets` (each key's `raw` value and `note`; dynamic and Doppler's managed secrets left out) | `GET /api/v3/secrets/raw` with `expandSecretReferences=false` per folder, `GET /api/v2/folders`, `GET /api/v2/secret-imports` |
| Environments | `--all-environments`: every config `GET /v3/configs` lists | `--all-environments`: every environment the project lists (`GET /api/v1/projects/{id}`; older servers' `/api/v1/workspace/{id}`) |
| Folders | none (a config is flat) | the source's folder; `--recursive`: every folder under it, each into its own folder under `--path` (8 levels, 2,000 folders at most). Without it, the folders under it are reported as left out. |
| Comments | a key's note → its comment | a key's comment → its comment |
| Imports | none | secret imports → folder imports ("Imports"), in reverse order (Infisical's bottom-most import wins, roll's first). A replication (it copies values), and an import of an environment or folder that isn't imported in this run, are reported and left out. |

- **Environments.** `--all-environments` puts each into the `--map` entry naming it, else into the
  roll environment of its own name, lowercased with `_` as `-` (`dev_api` → `dev-api`). A roll
  environment that doesn't exist stops the import before anything is written, naming it, unless
  `--create-environments` creates it. With `--map` or `--all-environments`, `--source` is the
  project alone (Doppler's project, Infisical's workspace id).
- **References stay references.** Values are read raw, so a value that follows another key still
  follows it in roll, instead of being a copy of what it computes to today:

  | Doppler | Infisical | roll |
  | --- | --- | --- |
  | `${KEY}` | `${KEY}` | `${KEY}` (the same folder) |
  | `${CONFIG.KEY}`, or `${PROJECT.CONFIG.KEY}` naming this project | `${env.KEY}`, `${env.folder.sub.KEY}` | `${target.KEY}` or `${target.folder.KEY}`: the roll environment that config or environment goes into in this run, and the folder where it lands under `--path` |
  | `${PROJECT.CONFIG.KEY}` of another project | `${@project.env.KEY}` | none: roll references stay in their project |

  A reference roll can't hold (another project, an environment not imported in this run, a folder
  outside the imported one, a `$` right before it) is never dropped: that key comes in as the value
  it computes to today (Doppler's `computed`, Infisical's expanded value), and the import names the
  key and the reason, never the value. Text roll would read as a reference is written `$${…}`, so
  it stays text. A reference into another environment needs `reveal` there, as any does.
- **Read before written.** Every environment and folder is read before anything is written. A key
  the token can't read (Doppler's `restricted`, Infisical's hidden values) stops it, naming the
  key; Infisical's personal overrides are left out. Each answer is read up to 16 MiB, with no
  redirects, so a token never goes to another host, self-hosted Infisical included. At most 50
  environments and 10,000 keys at once.
- **Writes.** Each folder is one change through the same import as a file, so a protected
  environment refuses it, or opens a change request with `--request`. Folder imports are added
  after the folder's own (never replacing them), and on a protected environment only an admin sets
  them.
- **`--dry-run`** prints the tree: each environment and where it goes (`(new)`, or missing), each
  folder with its key names, which keys become references and to what, which come in as their
  current value and why, each folder import, and what's left out. Names only, never a value. It
  writes nothing and creates no environment.

### VS Code

`apps/vscode` is roll secrets for VS Code (as Doppler's, Infisical's and 1Password's extensions):

- **Where the code reads a variable** (`process.env.X`, `import.meta.env.X`, `os.environ["X"]`,
  `os.getenv`, `os.Getenv`, `env::var`, `ENV["X"]`, `getenv`, `System.getenv`,
  `Environment.GetEnvironmentVariable`), a hover says which environments set it in the folder, and
  which this token can read don't. A warning marks a key roll sets somewhere but not in the
  workspace's environment (`STRIPE_KEY isn't set in staging (set in development)`); names roll
  doesn't know at all (`PATH`, `NODE_ENV`) are left alone. Names are completed where a name goes.
- **In a `.env` file**, a line with a plain value offers "Replace with `roll://ENV/KEY`" when the
  environment has the key, and "Move to roll": after a confirmation that names the project,
  environment and folder (and says when it replaces roll's value), the value is set in roll as one
  change and the entry becomes its reference, which `roll run --env-file` resolves. The file is
  read as the CLI reads it (a double-quoted value over several lines, a comment after its quote,
  the last entry of a key set twice; nothing is offered on a file the CLI would refuse), and the
  whole entry is replaced, every line of a multi-line key; if the entry changed while roll
  answered, it's left alone and the message says so. A protected environment's 409 says to open a
  change request in the dashboard.
- **What it reads**: the folder's grid (`GET …/grid`: names and which environments set them, never
  a value; `read` is enough), cached a minute. It writes only for "Move to roll". A value never
  goes into a message, a log or the extension's state.
- **Setup**: what `roll secrets setup` remembers for the folder (`~/.config/roll/secrets.json`),
  or the `roll.project`, `roll.environment` and `roll.path` settings. All of them, and
  `roll.apiUrl`, come from your own settings only, never a repository's `.vscode/settings.json`
  (which could send your token elsewhere, or point "Move to roll" at another project or
  environment), and a confirmation names the project it writes to. The status bar's
  `roll: shop · staging` chooses another environment for the workspace. The token is a project
  token kept in VS Code's secret storage (`roll secrets: Sign in`), or `ROLL_TOKEN`.
- Checked in code-server 4.96 (VS Code 1.96) against a live rolld: the hover, the warning, and a
  `.env` value moved into staging and replaced by `roll://staging/STRIPE_KEY`.

### Backup and restore

`roll secrets keygen` makes an X25519 key pair (the secret key in a 0600 file, the public key
printed); `roll secrets backup --to <public key> --out shop.backup` writes the whole project
(archive version 2) into a file only you can open. An existing file is replaced only with
`--force`, or when you answer `y` at a terminal: it may be the last good backup, and a new one made
with the wrong `--to` wouldn't open:

- every environment (with its base, labels, expiry, trust, protection, approvals and age limit),
  its folders, its own keys with their values, comments, tags and links, its imports, folder
  policies, the project's required keys and its encryption keys;
- the registrations its links name, with what they hold sealed: CAs and SSH CAs with their
  **private keys** (and a CA's certificates that haven't ended, revoked ones too, so its CRL stays
  whole), SaaS rotators, public certificates with their DNS credential, certificate and the
  project's ACME accounts, rotators, databases outside roll and GitHub Apps;
- its identities and syncs, and its settings (`history_days`, `validity_checks`, `leaks.rotate`,
  `breakglass`).

An archive is at most 48 MiB (its JSON, before sealing; `ARCHIVE_MAX`): a backup that would be
larger isn't made (409 `limit`, naming its size), and a scheduled one fails its run, which Health
lists (`backup_failing`), so nothing roll writes fails to come back. `…/restore` and
`…/backup/verify` take bodies up to 65 MiB (the sealed size of the largest archive, which the drill
reads from a bucket, with room for its envelope; an archive made before the cap restores up to
that too). Only the bytes received are held, never a size the archive states.

The archive is sealed to that key (`roll-seal-v1`, associated data
`roll-secrets-backup:<project>`), so the file is safe at rest anywhere and only the key's holder
opens it: nothing in it is in the clear, and only it carries registrations' keys out of roll.
`POST …/backup {recipient}` (admin and reveal over the whole project, audited `project.backup`,
whose row names the registrations it carried) is the call. Registrations' keys and credentials
(CAs', SSH CAs' and GitHub Apps' private keys, SaaS and DNS credentials, ACME accounts, rotators'
and outside databases' URLs) leave only in a person's backup (signed in) or the operator's, never
a token's: no route answers them to a token either. A token's backup holds the registrations by
name only, in `left_out`, and its answer's `warnings` names them. It leaves out two more things
the same way, naming them in `warnings`:

- **Syncs' credentials.** Each sync comes with its configuration but without its signing secret,
  and with its target's URLs by host only (a deploy hook's URL is often a credential itself, and
  no route shows it either). A restore brings it back paused with the reason `restored without
  its credential: set it again`, and resuming it is refused (409): make the sync again.
- **Encryption keys' bytes.** Each key is in the archive by name only, and named in `left_out`. A
  restore doesn't make it, and **data encrypted under it can't be decrypted after a restore from
  such a backup**: back the project up signed in, or as the operator, to keep it.

Linked keys carry their
link and no value: a restore issues its own credentials, from the restored registrations.
Personal values, history, leases and tokens aren't in it, and neither are registrations whose
trust names the project they were made in or that hold a token of the server's own: AWS roles and
IAM users (their ExternalId or subject is `roll-secrets:<project>`), GCP and Azure accounts (the
same subject), Kubernetes clusters, Snowflake accounts, Atlas projects, directories, gateways,
audit sinks and the backup schedule. The archive names the ones it left out (`left_out`).
So that a backup restores without the one person who holds its secret key, split that key into
shares (`roll secrets key split --file roll-secrets-backup.key`; see "Splitting the deployment
key").

Environments → Backup downloads the same file from the dashboard, sealed to a public key pasted
there: the browser never holds the secret key.

`roll secrets restore shop.backup --key roll-secrets-backup.key` opens it on the CLI's machine and
loads it into the selected project, which must have no secrets yet (`POST …/restore` with the
opened archive; admin, audited `project.restore`), on this server or another. Archives of version
1 still restore. An archive that sets who must approve (a protected environment, its approvers and
`bypass`, a folder's policy) or who may push past the leak hook (`breakglass`) decides for others,
as setting each does: it takes a standing admin's signed-in session or the operator's token (an
elevated admin's session 403; any other token, or a call through roll's MCP server even on the
admin's own session, 403 `needs_session`), asked before anything is
written. One without them is any admin's.

**A restore that stops part-way resumes.** Its first write checks the project is empty and marks it
restoring that backup (`<its project>@<its time>`), in one transaction, so two restores can't both
find it empty; its last write (identities, syncs, the audit row) clears the mark. Cut off in
between (a restart, a proxy's timeout on a big project), it finishes when the same backup is
restored again (`resumed: true`): registrations an earlier attempt made are reused by name, keys it
wrote are kept as they are (never written twice, so a linked one doesn't issue a second
credential), and settings, imports and policies are set again. While a project holds another
backup's mark and keys, a restore of a different one is a 409 naming the backup to restore again;
with no keys left, a new restore takes the project over. In order:

1. **Registrations** (and the settings), in one write, each made by the restorer (recorded as anything else they make
   is: their person, or their token), with a new id; links move to it. Each is checked first as
   registering it would be, without asking its service (that happens at its first use): a name
   roll takes, a rotator's URL, a database's URL and CA, a GitHub App's API and ceiling, a public
   certificate's CA (one this server orders from). A CA's policy, and its private key matching its
   CSR (pending) or its certificate: a root's self-signed, a CA's, valid now and name-constrained
   to its domains; an intermediate's certificate and chain checked as installing them is (the path
   to a root, validity, name constraints within its domains unless `unconstrained`, the policy
   narrowed). An SSH CA's policy as making one checks it, and its private key its public key's.
   One that fails is left out with a warning, never written unchecked. One this project already has
   by that name is kept as it is; a database reached through a gateway isn't restored (a backup
   carries no gateway). A restored CA signs with the same key, so every client that trusts it keeps
   trusting what it issues. The break-glass list then goes through what setting it does (`PUT
   …/breakglass`: a login binds to the one hook token that named it in this project, and the row
   `scan.breakglass`); a list it refuses (a pusher no hook here has named yet, or a policy with no
   break glass) isn't restored at all, so no one may push past the hook until an admin sets it, and
   a warning says why. The restore's audit row says whether it came back.
2. **Environments and keys.** Values are written before any environment is protected, so a restore
   isn't a change request; managed links issue fresh credentials from the restored registrations.
   That holds for the protection the empty project was born with too (production needing approvals
   under the policy's `production_approvals`): the restore's own writes into the project it claimed
   go in, and the protection stays. An archive that protects anything needs the restorer to decide
   for others, as setting that protection does.
3. **Identities and syncs**, in one write, with no maker: identities come back disabled and syncs
   paused, with the reason `restored from a backup`. Each identity is checked first as making it
   is: its TTL, an AWS one's role pattern, a machine one's empty fields, an OIDC one's issuer URL
   (or pinned keys), audience, subject and the shared-issuer rule (a GitHub identity for `repo:*`
   is refused), its address list, and a scope within what the restorer may grant; a sync passes
   roll secrets' policy as making it would, and its names' `template` and `keep_removed` the checks
   making it runs (a certificate sync has neither). A sync comes back with no names: the archive's
   `made` and stamps are its claim, never roll's record, so its first push sends every key, a
   sync touches only names it creates again (its old ones show as not synced, "…exists and roll
   didn't make it", until they're deleted there) or adopts from a sync of the same project deleted
   at the same place in the last 30 days (roll's own record: "A sync made again"), and names the
   archive's sync had pushed that the folder no longer has stay at the target. A certificate sync comes back with no
   `remote_id` either: a restore takes only `admin`, not `reveal`, so a forged archive's id would
   point the folder's own credential at any certificate it reaches (another team's) to replace or
   delete. Its first push after resuming imports a new certificate; the old one stays at the target
   until someone removes it or it expires. Nothing an archive carries grants authority. An admin enables or resumes each
   (`PATCH …/identities/{id}`, `PATCH …/syncs/{id}`) and becomes its maker then, so a restored
   workload acts only at the rights of a person who chose to turn it on. Enabling any identity runs
   the same checks again, so one written before a rule existed stays off. A machine identity comes
   back with no machines: their credentials are roll-access's, never in a backup, so each machine
   needs a new bootstrap token. The restore's warnings name each machine identity and how many
   machines were live at the backup.

What can't be restored (a link to a resource that project doesn't have, an import of another
project's folder, a registration that fails its check) comes back as a warning, by name, never a
value. A restore moves a project between roll servers, or brings one back after it was lost; for a
whole server see "Disaster recovery" below.

**The restore drill.** A backup nobody has opened isn't a backup. Both of these run where the
secret key is, open the archive there, and write nothing:

- `roll secrets backup verify shop.backup --key roll-secrets-backup.key` (or
  `--latest-from-bucket`, the schedule's newest, read through `GET …/backup/latest` still sealed)
  compares it with the live project (`POST …/backup/verify`, admin and reveal over the whole project, audited `backup.verify`):
  counts of environments, keys, registrations, identities and syncs; key names missing, changed
  (value or link compared by fingerprint, here and never answered) or added since;
  registrations missing or changed (key, certificate, credential); settings that differ; the
  registrations a backup doesn't carry; what a restore would leave out, and why (`refused`:
  a registration or an identity that fails its checks); and the machine identities whose
  machines need new bootstrap tokens after a restore (`machines`). A sensitive key's value isn't in a backup,
  so it's never compared. A token's verify answers counts only (`names: false`, each part's
  `counts`), compares registrations, encryption keys and syncs by name and count only (never
  by a key, a key's bytes or a sync's credential), and gets 10 a minute (as `/scan` limits a
  scanner): names of what differs, and anything about a key it can't take out, are a person's or
  the operator's.
- `roll secrets restore shop.backup --key … --dry-run` asks the same of the project it would load
  into: what it would bring back, whether that project has registrations already (one by the same
  name is kept as it is), and whether it still has keys (then it fails, as the restore would).

**Scheduled backups** (Vault's automated snapshots, Akeyless' DR): `PUT …/backup/schedule
{bucket, recipient, every_hours?, keep?}` (admin; default every 24 h, keeping 30, at most 500) writes the same
sealed file (`{sealed, context}`, as `POST …/backup` answers) into one of the project's own roll
buckets, as `roll-secrets/backups/<project>/<time>.json`, the first one at once. Each is read back
and compared before it counts, and the oldest beyond `keep` are deleted (only roll's own
`<time>.json` files there: nothing else in the bucket is touched). roll never holds the key
that opens them: the recipient's secret key restores one as above. One node runs each (a schedule
is claimed by moving its next time on). Setting one up asks what a backup asks (admin and reveal
over the whole project) and records its maker (the person behind a session or their own token); it
runs only while they may still manage and reveal the whole project, as they are then, and only into
a bucket the project still has. A token's schedule carries what a token's backup does: registrations and encryption
keys by name only, syncs without their credentials (`registrations: false`). An incident's cut-off pauses it (`paused_at`, `paused_why`); setting it
up again lifts that. `GET …/backup/schedule` says when the
last one landed, its key, and why the last attempt failed; `DELETE` stops it (what's in the bucket
stays). Drill one now and then: `roll secrets backup verify --latest-from-bucket --key …`.

### Disaster recovery

A project backup brings one project back. A whole server comes back from two things, kept apart:

1. **The control database**: `<home>/secrets.db` on one node (SQLite: copy it with
   `sqlite3 secrets.db ".backup secrets-copy.db"` or a filesystem snapshot, never a plain copy of
   a live file), or the system database's `secrets` schema with the rest of `ROLL_SYSTEM_DATABASE`
   (Postgres: your provider's snapshots and point-in-time recovery). The workspace's projects
   live beside it and come back with it. Every value, data key, registration key and audit row in
   it is sealed: the copy is useless without the next item.
2. **The deployment key**, `ROLL_SECRET_KEY` (or the KMS ciphertext and access to its KMS key, or
   enough holders of its shares: see "Splitting the deployment key"). Keep it out of the database's
   backups. Projects with a customer-managed key also need that KMS key to answer.

To recover: restore the database, start rolld with the same key (or start it sealed and have the
holders unseal it), and check `GET /v1/secrets/health` (`"key"`, `"resealed"`). Everything comes
back as it was, including what a project backup leaves out (identities with their makers, syncs,
sinks, AWS roles, gateways' registrations), because nothing moved: the project ids, the issuer's
signing keys and every trust that names them are the same. Machine identities' machines keep
working only when roll-access's store (`<home>/access.db`, or the system database's `access`
schema) comes back from the same moment: their credentials live there. Otherwise every machine
needs a new bootstrap token. A leaked deployment key with the
database is a leak of everything; rotate it as "Encryption" says.

When only some projects are lost (deleted past their recovery window, or broken by hand), restore
each from its project backup into a new project as above. Test both paths before you need them:
restore the database copy on a spare node, and `backup verify` the newest project backup.

### Checking against a template

`roll secrets check .env.example` compares the keys a `.env`-style template names (`KEY=…`,
`export KEY=…`, a bare `KEY`; not comments, nor the inner lines of a quoted value) with the keys the environment has, its imports and base
included, by name only: it reads no value, so `read` is enough. It lists each `missing` key and each
`extra` one, and fails when one is missing (with `--strict`, also when there's an extra), so a CI
step catches a variable the code started reading before an environment has it.

### References in files

As 1Password's `op://`: a file committed to the repository holds `roll://` references where values
would go, so it carries the shape of the configuration and no value.

- `roll://ENV/KEY` is a key in this project's environment, `roll://ENV/folder/sub/KEY` one in a
  folder, `roll://PROJECT@ENV/KEY` one in another project (its name, or its `prj_…` id with a
  scoped token; a name that more than one project has, under different owners, is refused: give
  the id). An environment is its slug, folders are letters, digits, `-` and `_`, and a key is a
  key's name. One parser decides what is a reference (`roll_secrets_ref::Reference::parse`, as
  every product's): exactly `roll://`, so ` roll://…` or `ROLL://…` is an error, never plain text.
- In the dashboard, a key's menu has **Copy reference**: the reference to the folder it's shown
  in, so it resolves to what that folder reads (its own value, an import, an inherited one). On a
  page that isn't https the browser has no clipboard, and the note shows the reference to copy.
  (The desktop app's deep links also start `roll://`, as `roll://agents/thread/…`; the two never
  meet: references are read from files and templates, deep links from the OS.)
- `roll run --env-file .env` (repeatable) adds a dotenv file's entries to the environment's:
  plain values as written, references resolved, and the file's entries win over the environment's
  (the shell's own variables still win over both unless `--override`). A file such as
  `DB_URL=roll://production/DATABASE_URL` and `PORT=8080` runs with production's value and 8080.
- `roll run` resolves the references in its own environment too, as `op run` does: `docker run -e
  DB_URL=roll://production/DATABASE_URL`, a CI job's `env:`, a manifest's. They're this machine's
  own settings, as trusted as an env file: the same audited reads under the caller's access, named
  on stderr (`resolving this shell's roll:// references: DB_URL`), masked as roll's values are, and
  kept in `--fallback`'s file as an env file's are. Like the shell's own variables they win over the
  environment's values, unless `--override`; a malformed one is an error naming the variable.
- `roll secrets render` resolves references in a template where they stand (a reference runs to
  the first space, quote, bracket or comma) and fills `${KEY}` around them; neither kind of value is
  read again as a template.
- Each environment and folder is one read through the same audited `values` route, under the
  caller's own access: a reference to an environment the token can't read fails, naming it, and so
  does one to a key that isn't set or doesn't resolve. Nothing new runs on the server.
- `roll run --watch` and `roll secrets render --watch` follow every environment a file references
  too (their digests, asked together, so ten folders wait for the slowest rather than their sum),
  and renew each dynamic credential's lease at its own project.
- A dotenv file is read as every `.env` is ("Quoting" under `roll run`): one `KEY=value` per
  line, a quoted value going on over as many lines as it takes; a quote nothing closes is refused,
  and its errors name the line, never its text.

### Other roll products

A roll product that needs an outside credential takes a `roll://ENV[/folder]/KEY` reference
where it would otherwise keep its own sealed copy, so the value lives once, in roll secrets, and
a rotation reaches the product without anyone pasting it again (as 1Password's `op://` and Vault
Agent's templates do).

- **Who chose it** decides how a product reads it:
  - **A person or a token** (roll search's snapshot repositories): the product calls
    `Secrets::bind_ref(resource, reference, caller)` when the reference is written, with the
    request's caller, and stores the opaque `Maker` it returns (it serializes as a string) beside
    the reference. Every read is `Secrets::resolve_as(resource, reference, &maker)` or
    `digest_as`: the reference reads *as its maker*, never as a runtime, through the same code a
    reveal runs. So a sensitive key is refused (when it's chosen, and at every read if it's tagged
    later), an import, a base or a `${…}` inside the value counts only where the maker may reveal,
    and folders a token's rules leave out stay out. The maker's rights are looked up on every
    read, never cached: a person while they can sign in and still own the project (an admin while
    they still are one), a token while it lives. An admin's session is kept as the person
    (`usr_…`), not `operator`. A workload identity's login can't choose one (400): it ends with its
    token. The audit row is still the resource's, naming the maker
    (`resolved KEY for search:search:logs, for usr_… (who chose it)`).
  - **A person or a token, for one request, and nothing keeps it** (roll apps' Cloudflare token,
    writing a domain's records): `Secrets::use_once(resource, reference, caller, purpose, to)`.
    The checks `bind_ref` makes, as the caller now: the one project that holds and stands for the
    resource, reveal on the folder, no protected environment for an untrusted copy, and no
    untrusted caller. `to` is the one host the product sends the value to, fixed in its code
    (roll apps' `roll_edge::acme::Cloudflare::API`, and `apps_control::dns::DigitalOcean::API`).
    - A sensitive key only by its owner's opt-in, as AWS resource policies and Vault's per-path
      policies let a secret's owner name its one consumer. Otherwise someone who may reveal the
      folder but not read the key would have roll act with it wherever it reaches (a DNS token
      writes records in every zone it can edit).
    - The opt-in is for one named use: `use_id`, a fixed id the product passes, a constant next
      to its fixed host (`apps.dns`, `apps_control::integrations::DNS_USE`). A key is opted in by
      the tag `use-<product>-<use>` (`use-apps-dns`; `roll secrets allow-use apps.dns CF_TOKEN`,
      `--off` to take it away). A use id names one fixed host, never two: a product that sends
      a value to another host passes another id, so an opt-in never reaches a host its admin
      didn't name. roll apps' are `apps.dns` (a Cloudflare token, to Cloudflare's API) and
      `apps.dnsdigitalocean` (`DNS_USE_DIGITALOCEAN`, `use-apps-dnsdigitalocean`: a DigitalOcean
      token, to `https://api.digitalocean.com`). A tag rather than a field because tags already live in the
      key's versions: history, rollback, change requests and the dashboard carry it with no new
      field in the contract.
    - The opt-in is the key's, not its value's, as an AWS resource policy is the secret's
      (`PutSecretValue` and replication never change it). What carries a whole tag list from
      elsewhere keeps the key's own `use-…` tags and `sensitive`, and never brings a `use-…` tag
      along (`names::carried_tags`): a promote (and so the dashboard's Compare), and roll search
      keeping a cluster's password with tags its caller chose. A rollback restores the tags as
      they were: going back to before an opt-in is what it means. A `.env` or JSON import only
      adds `sensitive` to what a key has; Terraform's `roll_secret` sends no tags.
    - Only an admin of the key's folder adds or removes a `use-…` tag, by any write (a set, a
      rollback, an applied change request): a writer's is a 403. A change request carries its
      approvers' authority: reviewing one takes admin of every folder it changes, so once
      approved it opts keys in or out whoever applies it, as long as an approver is still an
      admin of the key's folder (as they are now, as approvals count: a revoked token's approval
      is no authority). The change's audit
      row names it (`#12 1 changed; CF_TOKEN opted in for use-apps-dns`), and the approver when
      their authority did (`… (approved by token:tok_…)`).
    - Read only with `to`, for that exact use, and never for an untrusted copy. A person's or a
      token's `bind_ref`/`resolve_as` never reads it, opted in or not.
    No `Maker` is recorded, since nothing reads it later, so an approval of an `ask` there stands
    in for reveal: the permissions catalogue lends the reference's folder (`Lend::Each`), and the
    gate asks a person about that folder. Audited as `secrets.use` by the caller, naming the
    resource, the purpose, the use for a sensitive key, and the host (`used KEY once for
    apps:service:web (writing a domain's records at Cloudflare), as usr_…, a sensitive key, opted
    in for apps.dns, sent only to https://api.cloudflare.com/client/v4`).
  - **A deployer, for the resource's own runtime** (roll apps' git login: a person pastes a deploy
    token, tagged sensitive, and the service's login refers to it):
    `Secrets::bind_ref_runtime(resource, reference, caller, runtime_env)`. The contract is the
    product's: it calls this only after its own check that the caller holds deploy on the
    resource in `runtime_env` (for roll apps, naming the login is already `deploy`); anything else
    calls `bind_ref`. Whoever may deploy there can already run code that reads that environment's
    sensitive keys, so this adds no reach:
    - A reference to exactly `runtime_env` is a *runtime binding*. Its `Maker` serializes as
      `usr_…@runtime:production` (a plain maker's format is unchanged). It reads that one
      environment as the resource's runtime: sensitive keys included, imports and bases as the
      runtime follows them, within the resource's trust (its one trusted project, and an untrusted
      copy still reads as an untrusted caller, so no protected environment and no sensitive key).
    - Every `resolve_as` and `digest_as` still checks first that the maker can sign in, still
      reaches the project and may reveal the folder, and refuses otherwise.
    - The audit row is `<resource> (runtime read for <maker>)`, e.g.
      `apps:service:web (runtime read for usr_…)`.
    - A reference to any other environment binds by the maker's rules above, and a runtime
      binding refuses any environment but its own. A workload identity's login is refused here
      too.
  - **The operator** (roll storage's replication targets, which only the operator writes):
    `Secrets::resolve_for` / `digest_for` read as the project's runtime, sensitive keys included.
    These and runtime bindings are the only references a sensitive key reaches.
- **Which products.** roll storage's replication targets to buckets outside roll: the access key
  id and the secret (`POST /v1/storage/replication-targets` with
  `"secret_access_key": "roll://prj_…@production/AWS_SECRET_ACCESS_KEY"`). A target's references
  name their project by its `prj_…` id: the bucket replicating only proves which projects stand
  for it, so without one, anyone who may set another bucket's replication could point it at the
  target and have roll sign for the target's endpoint with that bucket's project's credential. roll search's
  snapshot repositories take them through `bind_ref` (#361). roll code's reviewer provider keys
  do too (`PUT /v1/code/owners/{owner}/review-provider` with `"api_key": "roll://production/ANTHROPIC_API_KEY"`):
  bound to whoever sets it for `code:review:<owner>`, read as them on every review, and a review
  that can't read it any more says why instead of running. No canvas holds a roll code owner, so
  its project is the one whose canvas holds one of the owner's repositories and stands for it,
  named in the reference when there are several. Pasted keys are still sealed in roll code's own
  table. An agent machine's endpoint key can be one too (an endpoint's `key_ref`,
  docs/code/agents.md "Endpoints"). It's bound to whoever sets it for `agent:<machine>`, through
  the same project. roll code's relay reads it as them after each of the machine's `hello`s (a
  digest each time, the value only when it moved) and sends it sealed to the daemon, never kept.
  Once they can't read it, the daemon is told why and the endpoint has no key. The model
  gateway's upstream keys can be one too (an upstream's `key_ref`, docs/code/gateway.md
  "Upstreams"). They're bound on `gateway.configure`, read as the host machine
  (`agent:<machine>`), and sent the same way. A refusal leaves the upstream with no key and bars
  its provider, so no other key of it is tried.
  roll's MCP gateway takes one as a project upstream's credential (docs/mcp.md, "The credential").
- **Who reads it.** The product asks rolld in process (`resolve_as` or `resolve_for`), naming the workspace resource that needs the value: a replication target
  resolves for the source bucket that replicates through it. The project is the one whose canvas
  holds that resource *and* that stands for it (`Workspace::trusts`): a person's canvas only
  for what's theirs, never membership alone. A reference names a project
  (`roll://PROJECT@ENV/KEY`) only if it's that one, and several such projects need it named.
  Why one doesn't resolve stays in rolld's log: storage tells an S3 client setting a bucket's
  replication only that the target's credentials don't resolve, never "protected" or "no such
  key", which would say which keys exist where.
- **Protected environments.** As a roll apps service reads its own environment: a resource its
  project stands for reads as that project's runtime (or, through `resolve_as`, as its maker),
  protected environments included (sensitive keys only through `resolve_for`). An ephemeral environment that isn't trusted never reaches a protected one (its base,
  an import or a reference), and what only comes from there is refused as protected. A dynamic
  credential is refused: a product keeps its connection past any lease.
- **Untrusted copies.** A product passes `ResourceRef::untrusted()` for a resource that keeps
  another's id but whose code or data didn't come through that resource's owner: a branch (roll
  search's branches keep their cluster's id), a copy or a clone, anything like a preview. It then
  reads as checks, sandboxes and previews do (`Secrets::untrusted`, not a runtime): a protected
  environment, or a key only one holds, is refused as protected, and a sensitive key as can't be
  used. The hint only narrows; nothing widens a resource past its project's runtime. A restore of
  the resource itself (its own snapshot or backup, back into it) stays trusted.
- **Audit.** Every read is `secrets.resolve` by the resource, named `<product>:<kind>:<ref>`
  (`storage:bucket:photos`, `search:search:logs (untrusted)` for an untrusted copy), with the one
  key read.
- **Refusals** say which part failed, never the value: no project, not trusted, not allowed (the
  caller choosing it may not reveal it), maker unreachable (`Refusal::MakerUnreachable`: the maker
  can no longer reveal it, or sign in; 403 `maker_unreachable` over HTTP), no such key, protected,
  or can't be used (a dynamic credential, a sensitive key for anyone but a trusted runtime, a
  reference inside the value that doesn't resolve). `digest_for` and `digest_as` refuse exactly what their
  resolve would; `bind_ref` refuses what `digest_as` would for the caller (it decrypts nothing, so
  a `${…}` reaching a sensitive key fails at the first read).
- **Rotation.** Nothing is cached across calls in roll secrets. A product keeps what it built
  (storage: one client per target and source bucket) while the folder's digest
  (`Secrets::digest_for`, no value, not audited) stays the same, and resolves again when it
  moves, so the next connection after a change in roll uses the new value. A reference that stops
  resolving fails visibly where the product works (storage: replication waits and retries, with
  why in its log), and nothing is dropped.
- **Who may write one.** Storage takes references in a replication target only from the operator
  (its token, an admin's session): a scoped token that manages targets could otherwise point a
  reference at any key the bucket's project holds and send it to an endpoint it chose. Search
  takes them only through roll's API (`PUT /v1/search/clusters/{id}/repositories/{name}`, bound
  with `bind_ref` as the caller), never through the cluster's own endpoint.

### Templates

For a tool that reads a config file rather than its environment, `roll secrets render
config.tpl --out config.yml` fills each `${KEY}` from the environment (resolved, so references,
imports and links count) and writes the file 0600; without `--out` it prints it. A key with no
value fails the whole render, naming every such key, so a half-filled file is never written.
`\${KEY}` stays a literal `${KEY}`, and anything else (`$KEY`, `${KEY:-default}`) is left as
written, so shell snippets in the file survive. The values are read through the same audited
`values` route `roll run` uses; nothing new runs on the server.

With `--watch` it keeps running, like `roll run --watch`: it checks the environment's digest every
`--interval` seconds (default 5), renders again when it changes, and replaces the file whole (a
file beside it, then a rename, so a reader never sees half of one) only when the text changed;
then `--exec "systemctl reload nginx"` runs through `sh -c`. A render that fails (a key deleted, a
read with no answer) leaves the last good file in place, says why, and is tried again as `roll run
--watch`'s reads are (1 s doubling up to `--interval`); a refused token (401) ends it non-zero. Dynamic credentials' leases are renewed every 10
minutes.

### Finding a key

`roll secrets find STRIPE_KEY` (or `GET /v1/secrets/search?key=`) lists every project, environment
and folder that holds a key, among those the caller may read (a token, its own project's), with its
version, when it changed and whether it's linked: never its value. `STRIPE_*` finds every key that
starts with `STRIPE_`, case-sensitive as keys are (`stripe_*` finds nothing), on one node and in a
cluster alike. For rotating an organisation-wide key: where is it, so nothing is missed.
- Only the projects the caller's grant names are read (a token's project, a person's
  memberships), as a key range on an index: other tenants' rows are never scanned. A token limited
  to some keys finds those keys.
- It answers `{places, truncated}`: at most 500 places, from at most 100,000 rows read. `truncated`
  says there are more; narrow the key (a longer prefix, or the exact key) for the rest.
- 30 searches a minute per caller, across every node (429 past it).
In the dashboard, "Set everywhere…" under an exact key's places then gives each place one new value:
one change per environment, a change request where it's protected, and a linked place rotated by
its provider instead; each place's outcome is listed, so a refusal in one doesn't hide the rest.

### Sharing a value once

`roll secrets share STRIPE_KEY [--views 1] [--ttl 24h] [--note …]` (or a value on stdin) prints a
link that opens once, or `--views` times, before it expires (5 minutes to 7 days), for handing a
credential to someone outside roll. `roll secrets open <link>` and the dashboard's share page
open it.

- With `ROLL_WEB_URL` (the dashboard's address) set on rolld, `POST …/shares` answers `link`
  (`<dashboard>/share/<id>`), and `roll secrets share` prints `link#key`.
- **The server never sees the value.** The client encrypts it with a random 256-bit key
  (AES-256-GCM, `roll-share-v1` as associated data) and puts the key in the link's `#fragment`,
  which browsers never send. The server keeps the ciphertext, and drops it at the last open, at
  expiry or when it's revoked.
- **Opening is a `POST`** (`/v1/secrets/shares/{id}/open`), so a chat's link preview, which only
  `GET`s, can't use it up. `GET /v1/secrets/shares/{id}` shows the note and the opens left. Both
  routes are public; the id is 120 random bits.
- Creating, opening (with the opener's address) and revoking are in the project's audit log.
  `GET …/shares` lists a project's shares (never their ciphertext); `DELETE …/shares/{id}` revokes
  one: its maker's or a project admin's. The maker is the person, however they made it, so a
  share `roll secrets share` made through `roll login` is revoked from their dashboard too, and
  after `roll logout`. The same goes for cancelling a secret request and ending or renewing a
  lease. A token with no person counts only as itself. A project has at most 200 open at once.
- **It opens at its maker's rights now.** Opening checks that whoever made it may still `reveal`
  where it came from, or in the project for one without `from` (`registration_reaches`: a
  person's token stands for its person). One whose maker was removed, demoted or disabled ends
  unopened (404, a `share.revoke` audit row). An admin account's session is recorded as the person (their `usr_…`, not
  `operator`); open shares an admin's session made before this are `operator`, which always
  passes, and health flags them (`operator_made`). A member removed or an account disabled ends
  their shares at once too (docs/accounts.md, "Offboarding").
- **Where it came from.** A share of a stored key (the CLI's `share KEY`, a key's "Share once" in
  the dashboard) says so: `from: {environment, path, key}`, checked against the caller's `reveal`
  there, and only there (rolld's gate decides it in that environment and folder too, so a token
  limited to `development` shares from there and never from `production`). A `key` that isn't a
  key's name is a 400: it would never meet a key's cut-off. The server can't see that the
  ciphertext holds that value; it records the claim so an incident's cut-off of that key or folder
  expires the share ([Reach](#reach)). A share without `from` (a value typed or piped in) is
  counted by reach as `unattributed_shares`.

### Asking for a value

The other way round, as Infisical's secret requests: a link that asks someone outside roll (a
vendor, a contractor) to send a value in. `roll secrets request VENDOR_KEY [VENDOR_SECRET…]
[--note …] [--expires 7d] [--answers 1]` prints the link (only `/request/<token>` when neither
rolld nor the CLI knows the dashboard's address: open that path on the dashboard); in the dashboard, a folder's **Request a
value…** makes one, and Access → Secret requests lists them with **Cancel**. `roll secrets
request` alone lists them, `roll secrets request --cancel ID` cancels one.

- **Asking is a `write`** on the folder (`POST …/environments/{env}/value-requests?path=`): the
  answer is written as whoever asked, as they can write when it arrives (a person who can't sign
  in any more, or a revoked token, and the link is a 410: its page says so when it loads, before
  anything is sealed, naming no one, and the request closes, audited as a `value_request.cancel` by
  `roll:requests`). Only an asker who's really gone or can't write closes it: when roll-access
  can't be asked for a moment (its database didn't answer), the page and the answer are a 500
  that a retry gets past, and the request stays open. A workload identity's login can't ask (403):
  it ends with its token, so nothing could answer as it. An admin account's session is recorded
  as the person (`created_by` their `usr_…`, not `operator`), so a demoted admin's link writes
  only where their roles now let them, and a disabled one's is a 410. Requests an admin's
  session made before this are recorded as `operator` and answer with the operator's rights until
  they end: health flags the open ones (`operator_made`). 1–20 key names, a note (shown on the
  page), an expiry from 5 minutes to 30 days (7 days by default), and how many times it may be
  answered (1 to 10, once by default). A project has at most 200 open at once.
- **The link's token is the capability, not the id.** Asking makes an answer token (`rlq_` and 40
  characters, the last 6 a checksum, as roll's other secrets): `create` answers it once (`token`,
  and `link` as `<dashboard>/request/<token>` when rolld has `ROLL_WEB_URL`; the dashboard makes the
  link from its own address otherwise). roll keeps only its SHA-256; the list and the record never
  carry it, so reading a project's requests (`read`) can't answer one. The id (`vrq_…`) stays for
  listing and cancelling, and is what the boxes are bound to. The token is a roll credential to
  the MCP guard and leak scanning: one written where others read it is refused, and one found in a
  landing or reported by GitHub's secret scanning cancels its request at once (audited as
  `value_request.cancel` by `leak`).
- **The page** (`<dashboard>/request/<token>`) shows the note, the key names, and who asked and for which project as roll
  knows them now (`asked_by`: a person's handle, a token's person's, or "the operator"; `project`: its name), so a note
  can't pass itself off as someone else's on roll's domain (1Password's item sharing names its sender). Never the
  environment. Whoever has the link
  pastes the values and sends them; the page shows nothing back.
- **Sealed from their browser.** Each request has its own X25519 key pair, made by roll. The page
  seals each value to its public key (`roll-seal-v1`, as backups and endpoint keys are, with
  `roll-secret-request:<id>:<KEY>` as associated data, so a box only opens as that key of that
  request); the secret key is kept sealed with the project's data key, as every value is, and is
  dropped when the request closes. roll opens the boxes only inside the write that lands them, so
  the value is in the clear nowhere between the answerer's browser and its encrypted version: not
  in a proxy, a request log or the dashboard's server. Unlike a share's, the value is meant for
  roll, which must be able to read it in the end; a key only the asker's browser held would only
  add a step (they'd open it and write it themselves).
- **It lands** as one change on the folder, by `request:<id>` with "asked by …" in its message,
  or, where the folder needs approval (a protected environment, a folder policy), as a change
  request by whoever asked: an approver other than them approves it. The answer is claimed in the
  same transaction, so an answer that doesn't land (a value that doesn't fit its typed key, a box
  that doesn't open, a missing key) uses nothing up, and a request answered once never lands twice.
- **Stored as sent.** An answer is never a reference: a `${` in it is kept with the references'
  escape (`$${`), so `${production.DB_PASSWORD}` sent for `VENDOR_KEY` resolves to that text,
  never to production's password, and a vendor's value that happens to hold `${` arrives intact.
- **No replays.** A request keeps a digest of every box it has landed and refuses an answer that
  repeats one (409). The digest is of the box's decoded ephemeral key alone: each box has its own,
  bound into its key, so an answer sealed afresh never repeats one, boxes seen on the way can't be
  sent again to use up the answers left, and changing anything around the key (an encoding, the
  version) doesn't make a replay look new. Only `"v": 1` boxes open, everywhere roll opens one.
- **Audited** when it's asked for (`value_request.create`), answered (`value_request.answer`, with
  the answerer's address) and cancelled (`value_request.cancel`); the change or change request is
  audited as any other. The environment's notify URL hears that it landed (key names and the
  change, never a value); a change request's own notice goes to its approvers.
- **The public routes** are `GET /v1/secrets/value-requests/{token}` (`{id, note, keys, asked_by, project,
  expires_at, public_key}`) and `POST /v1/secrets/value-requests/{token}/answer` (`{values: {KEY:
  box}}`, 204). An unknown token, a request's id, or text whose checksum fails is the same 404
  naming nothing; one answered as often as allowed, expired or cancelled is a 410 `gone`.
  Answers are capped at 5 a minute per request (counted in the request's row, so every node
  shares it and attempts at other requests never reset it) and 10 per client address (429), and a
  value at 64 KiB, as a share's.
- **MCP**: there's no tool for it. The link is for a person outside roll, and an agent that may
  write a folder can already set its values; `GET …/value-requests` is readable through the API
  with `read`.

## Syncs

A **sync** pushes an environment's resolved values to a platform outside roll, one way, whenever
they change: GitHub Actions secrets, GitLab CI/CD variables, Azure DevOps variable groups, Vercel, Netlify, Render, Fly.io,
Railway, Heroku, DigitalOcean App Platform, CircleCI, Bitbucket Pipelines, Terraform Cloud, Cloudflare Workers, AWS Parameter Store and Secrets Manager, Google Secret Manager, Azure Key Vault, a Kubernetes Secret, an endpoint
of the team's own, or a deploy hook that only hears that something changed; also Cloudflare Pages,
Supabase Edge Functions, Azure App Configuration and a HashiCorp Vault (or OpenBao) KV secret.
A certificate kind pushes a `pki` or `public_cert` key's certificate, private key and chain where TLS terminates
instead: AWS Certificate Manager, an Azure Key Vault certificate or a Cloudflare custom certificate
("Getting certificates where TLS terminates").
Infisical's "secret syncs" are the reference. roll secrets stays the source of truth: a sync never reads from its
target, and a value edited there is overwritten at the next
change of that key. Before one is added, `POST …/syncs/preview` (`roll secrets syncs add … --preview`, the form's
Preview) says what it would push, names only, without calling the platform: its names after `keys`
and `prefix`, the credential keys it reads (never pushed), and any credential or listed key the
folder doesn't have.

roll-secrets knows no platform. Each kind is a `SyncTarget` (`crates/roll-secrets/src/syncs.rs`)
that rolld registers (`crates/rolld/src/secrets/syncs.rs`), as link providers are:

```rust
pub trait SyncTarget: Send + Sync {
    fn kind(&self) -> &str;                                   // "github", "webhook", "notify"
    fn label(&self) -> &str;
    fn fields(&self) -> &[SyncField];                         // what the dashboard asks for
    fn values(&self) -> bool { true }                         // false: pushes carry key names only
    fn signed(&self) -> bool { false }                        // a signing secret, shown once
    fn credentials(&self, target: &Json) -> Vec<String> { vec![] } // keys holding its token
    // On create and before every push; `resources`: the project's canvas, as (kind, ref).
    fn check(&self, project: &str, resources: &Resources, target: &Json) -> Result<()>;
    // A name the platform won't take (its charset, Supabase's `SUPABASE_`): refused on create,
    // preview and every push.
    fn refuses(&self, name: &str) -> Option<String> { None }
    // A name as the platform compares names (GitHub upper-cases): two that fold to one are a 409.
    fn fold(&self, name: &str) -> String { name.to_string() }
    // Exactly where it writes, for a sync made again to adopt its predecessor's names.
    fn place(&self, target: &Json) -> String { default_place(target) }
    // `push`: the values by target name, which names changed, which were removed, the digest,
    // the signing secret, the resolved credentials, an AWS session (`aws_role`), and `owned`:
    // the names the sync made there (`Push::unowned`, `writable`, `deletable`).
    fn push(&self, target: &Json, push: &Push) -> Result<()>;
    // A certificate kind: pushes one managed `pki` key's certificate through `push_certificate`.
    fn certificate(&self) -> bool { false }
    // A project AWS role (by name) roll assumes for each push (`Push::aws`).
    fn aws_role(&self, target: &Json) -> Option<String> { None }
    // `remote`: what the target called it last time; answers what it's called now (`remote_id`).
    fn push_certificate(&self, target: &Json, push: &Push, cert: &Certificate, remote: Option<&str>) -> Result<String>;
}
```

A sync is `{id: "syn_…", environment, path, kind, target, keys, prefix, status, last_digest,
last_synced_at, error, remote_id?}` (`remote_id`: a certificate kind's, what the target calls the
certificate):

- **As whom.** Its maker's access now (`sync:<id>`), checked before every push: they must still
  `reveal` the folder and still be allowed to make the sync (`admin`, or `reveal` for a product's
  own kind), as an export is read only while its maker may still share the folder. A maker who's
  gone, or demoted (an admin made developer), stops it: "make the sync again", and Health lists it
  (`sync_stopped`).
- **What it pushes.** The folder's effective values (own, imported, inherited from a base),
  resolved, as `roll run` gets them. `keys` limits it to some keys (default: all); `prefix` is put
  in front of every name at the target (`prefix: "APP_"` pushes `DB_URL` as `APP_DB_URL`).
  `template` names keys beyond that, as Infisical's key schema does: `{{key}}` exactly once, with
  `{{prefix}}`, `{{environment}}` (the slug) or `{{ENVIRONMENT}}` (upper-cased, `-` as `_`) and
  literal `A-Z a-z 0-9 _ . - /` between them, 128 characters at most (`{{ENVIRONMENT}}__{{key}}`
  pushes `DB_URL` from `staging` as `STAGING__DB_URL`; `--template` on `syncs add`). `prefix` is
  the template `{{prefix}}{{key}}`, the default. A template is checked when the sync is made, and
  so are the names it gives against the platform's own (`SyncTarget::refuses`), as each push checks
  them again: an environment variable's `[A-Za-z_][A-Za-z0-9_]*` for the variable kinds (Vercel,
  Cloudflare, Render, Netlify, Fly.io, Railway, Heroku, CircleCI, Bitbucket, GitLab, Cloudflare
  Pages, DigitalOcean, Terraform Cloud, Supabase), GitHub's and Azure Pipelines' own rules, a
  Secret's `[-._A-Za-z0-9]` for Kubernetes, `[A-Za-z0-9_-]` for Google Secret Manager,
  `[0-9A-Za-z-]` (with `_` as `-`) for Key Vault, and a path's letters, digits and `_.-/` for
  Parameter Store. Names that go into a URL path are percent-encoded too. **Two names that are one
  at the target.** A platform that ignores case (GitHub, Azure Pipelines, Key Vault, where `_` is
  `-` too) holds `db_url` and `DB_URL` as one variable, so removing one would delete the other's
  value and the survivor would never be pushed again: a sync whose names fold together there is
  refused, 409 naming the pair, when it's made or previewed, and a push that would send both fails
  with that error before anything is sent. `keep_removed: true` (`--keep-removed`) keeps a key
  removed in roll (deleted, or left out by `keys`) at the target instead of deleting it there: it
  leaves the sync's stamps, so if it comes back it's pushed again. Neither applies to a
  certificate sync. Personal
  values never sync, and neither do dynamic links (a short-lived credential would expire at the
  target): a dynamic key, or a reference that can't resolve, is left out and named in `error`.
- **When.** A change marks its project's syncs due in the same transaction (as does roll rotating
  a live link's resource). Commit wakes the sync worker, which checks marked syncs and sleeps
  until the next retry or new work. A separate sweep checks the rest every 30 seconds, least
  recently checked first. Both compare the
  sync's environment `digest` (the hash `roll run --watch` polls) with the sync's
  `last_digest`. A sync whose digest moved is claimed with a compare-and-swap on its
  `running_until` (5 minutes), so two nodes never push one sync at once. The push renews its hold
  every minute while it runs (a compare-and-swap on its generation), so a long first push (a
  thousand Key Vault secrets) is never overtaken; only a push whose node stopped is, once its last
  hold ends. Each claim is a new
  `generation`, and a push records its outcome only while the sync still has it: one that outlived
  its hold and was overtaken never overwrites the newer push's record. Its values may still have
  reached the target after the newer one's, so it counts as `lost`, the sync is due at once, and
  the next push sends every key again. A new sync first pushes
  within seconds. `POST …/syncs/{id}/run` queues a push of every key, whatever the digest says,
  and answers at once (202, the sync with `queued: true`). The sync worker pushes it,
  so a slow target never holds the request, and `GET …/syncs` shows it `queued` until then, and
  `last_synced_at` or `error` after. It ends a failing sync's wait too. The
  worker takes only the syncs a change marked. A credential changed where roll doesn't see
  it (SQL, a product's own automation) reaches syncs at the next 30 s sweep, through the digest.
- **Only what changed.** A sync remembers a stamp per name it pushed (the secret's id, version,
  fingerprint and link: no value). A push carries the values of every synced key and says which
  names `changed` since the last push, and which were `removed`: synced before, gone now (deleted,
  or left out by `keys`). Targets that set one value per call (GitHub) send only the changed ones
  and delete the removed ones at the target.
- **As whom.** A sync resolves with the access of whoever created it (`created_by`), looked up at
  every push: a person while they can sign in and still reach the project (an admin's session is
  kept as the person, `usr_…`, so a demoted or disabled admin's syncs stop), the scoped token that
  made it (a revoked or expired token stops the sync with an error), or the operator for the
  deployment's own token. A workload identity's login can't make one (400). Syncs an admin's
  session made before this are `operator` and stay so: health flags them (`operator_made`). So a reference to an environment its creator can't reveal stays unresolved. Every push is
  audited as `sync.push` by `sync:<id>`, with the keys it pushed or removed (roll's names, without
  the prefix) and never a value; a push that fails is audited too, once per new error (below).
- **Errors** name keys and the target, never a value: `github owner/app: 404 Not Found`,
  `DB_URL: ${staging.X} doesn't exist`. A failed push keeps the previous `last_digest` and is tried
  again after 5 minutes, then after twice as long each failure in a row, up to 6 hours (longer when
  the platform asked for it: `Retry-After`). It's audited as `sync.push` and sent as `sync.failed`
  once per change: its first failure, or an error other than the last one; the same error again is
  only counted. A sync that has failed for 24 hours pauses (`paused_why: "failing since …"`), once
  more audited and sent, shows on Health (`sync_stopped`), and waits for an admin to resume it
  (`PATCH …/syncs/{id}`) once it's fixed. A push that succeeds clears the count. Deleting a sync leaves what it pushed at the target (a certificate sync
  can remove its certificate: "Getting certificates where TLS terminates"). Deleting its
  environment or project deletes the sync.
- **Deleting its folder stops it.** Its next push would find the folder empty and remove every name
  it pushed at the target (roll apps deletes a service's folder with the service, say). So deleting
  a folder pauses the syncs of that folder and those under it, in the same write, with a
  `paused_why` that says so. What they pushed stays at the target. Resuming one (`PATCH
  …/syncs/{id}`) pushes the folder as it is then, removing at the target what's gone; deleting the
  sync leaves the target as it is.
- **URLs in a target** (a deploy hook's, a chat's webhook: often credentials themselves) are kept
  sealed with the project's data key, bound to the sync, and the stored target names them by host
  only. A sync made before that has them sealed the next time it's read or pushed.
- **A product's own kinds** (`SyncTarget::internal`: `search-inference`) are made by that
  product's route (`Secrets::create_product_sync`), never `POST …/syncs` (400), and aren't offered
  in `GET …/syncs`'s `kinds`; they're listed, run and deleted like any sync. The product checks its
  own side (roll search: who may change the cluster), and `reveal` on the folder is enough to make,
  run or delete one, as reading the value and pasting it there would be; `admin` may delete one
  too (it doesn't include `reveal`, and stopping a sync sends nothing).
- **Who.** Creating, editing, deleting and running a sync need `admin` on its environment: it
  sends values out of roll. Listing needs `read` and shows the syncs of environments the caller can
  read.
- **Editing.** `PUT …/syncs/{id}` (`roll secrets syncs edit`) replaces a sync's `target`, `keys`,
  `prefix`, `template` and `keep_removed`, checked as making one is, and keeps its id: its subject
  (which a cloud's trust names) and its audit trail stay, as Doppler's and Infisical's edits do.
  Its kind, environment and folder stay too (make another sync for another folder). A URL shown by
  host only (`https://hooks.example.com/…`) keeps the one the sync has. Its credentials are pinned
  as they are then (below). A target that writes somewhere else (another `place`) leaves what the
  sync made at the old one as deleting it would (a tombstone a sync made again there adopts) and
  starts with nothing of its own at the new one; the same place keeps its names, and a key the
  edit leaves out is removed there at the next push, as `keys` does. 409 `running` while a push
  holds it; it's due at once, and audited as `sync.update` naming what changed. A product's own
  kind is edited by its product (400).
  - **The editor becomes its maker.** Choosing where a sync pushes is making it: a kind that pushes
    values needs `reveal` on its folder too (403 otherwise), and the sync pushes at the editor's
    rights from then on ("What a person made acts later only at their rights now"), never its
    previous maker's to a target they didn't choose. The audit row names both. Pausing and resuming
    (`PATCH`) keep the maker, as the target doesn't change; resuming pins the credentials as they
    are then, as below.
- **Only what roll made.** roll never overwrites, narrows or deletes a variable or secret at a
  target that it didn't make, on every kind. A sync records the names it created there (`made`,
  kept whatever a push's outcome; a sync from before the record counts the names it had pushed).
  Only those are updated or deleted (`keep_removed` still applies). Before its first write of a
  name it looks the name up (a lookup per name, or one listing of the target: Vercel's variables,
  a Worker's secrets, Heroku's config vars, Bitbucket's variables, an app spec's, Fly's and
  Railway's GraphQL, Supabase's secrets, a Pages environment's; Parameter Store writes a name it
  didn't make with `Overwrite: false`). One that exists is the team's: it's left alone, the key is
  named under "not synced" ("a variable of that name exists in vercel shop-web and roll didn't make
  it") and shows on Health, and the other keys still push. It's tried again at the next push, so it
  syncs once that variable is gone there. A removed key is deleted only if the sync made it. Kinds
  that keep a mark at the target instead (`managed-by=roll-secrets` on Google's, Key Vault's, App
  Configuration's, Secrets Manager's, Vault's and Kubernetes' objects, Terraform Cloud's
  description) go by the mark, and beside it they write the sync's own, `roll-sync=<mark>` (32 hex
  digits of the project and the sync's place: its kind, environment, folder and target; Kubernetes'
  label `roll.sh/sync`, Terraform Cloud's description `managed by roll secrets (roll-sync <mark>)`):
  an object with another sync's mark (staging's and production's syncs writing to one Key Vault, two
  projects sharing a cluster's Secret) is another sync's, never written or deleted, and named under
  "not synced" ("exists and another roll sync made it"). A sync made again at the same place, or
  edited back to it, has the same mark. An object with the old mark alone (made before) counts as
  the sync's that writes it; Key Vault, App Configuration, Kubernetes and Terraform Cloud write
  their marks again on each write, so it takes the new one then. A kind writing one name per object
  (Google, Key Vault, App Configuration, Terraform Cloud) skips a name it may not write and pushes
  the rest; one writing one object (Secrets Manager, Vault, Kubernetes) fails the push with the
  reason, since nothing could be pushed. A `webhook` or `notify` sync writes nothing of anyone's.
- **A sync made again.** A sync's record is per sync, so one made again (the remedy for a stopped
  sync, Terraform replacing a sync on any edit, a restore) would otherwise refuse every name its
  predecessor made, and a rotated value would never reach the target. So deleting a sync keeps the
  names it made as a tombstone (`sync_tombstones`, names only) keyed by its project and exactly
  where it wrote: its kind, environment and folder, and its target (`SyncTarget::place`: the
  target's fields but the keys holding credentials, URLs by host only; GitHub's
  `github:repo:owner/name[:env:…][:dependabot]` or `github:org:…`, without `repos`). A sync of the
  same project at the same place adopts them at its next push, audited as `sync.adopt` ("adopted
  2 names that deleted sync syn_… made at the same github target"), and the tombstone goes. Another
  project, folder or target never adopts them. Tombstones are kept 30 days, then forgotten (what
  they name stays at the target, as it did when the sync was deleted). The `sync.delete` audit row
  says how many names wait. A restore still starts with no names of the archive's; a restored sync
  adopts from its own project's tombstones like any other.
- **Certificate kinds** (`SyncTarget::certificate`: `aws-acm`, `azure-keyvault-cert`,
  `cloudflare-cert`; `GET …/syncs`'s kinds say `certificate: true`) push one key's certificate, not
  values: `keys` names exactly one key of the sync's own folder linked `managed` to a project CA, with
  no `prefix`, and the maker needs `reveal` there too. See "Getting certificates where TLS
  terminates".

| Kind | Target | Pushes |
| --- | --- | --- |
| `github` | `{repo: "owner/name", environment?: "production", secrets?: "actions" \| "dependabot"}` or `{org: "acme", repos: ["web"], secrets?}` | Repository Actions secrets, a GitHub environment's, a repository's Dependabot secrets, or an organization's Actions or Dependabot secrets, through roll's GitHub App |
| `webhook` | `{url, recipient}` (a base64url X25519 public key) | Every synced value, sealed to `recipient`, POSTed to `url` |
| `notify` | `{url}` | No values: that the environment changed, and which keys, POSTed to `url` (deploy hooks) |
| `vercel` | `{project: "<id or name>", team?: "<team id>", target: ["production" \| "preview" \| "development", …], token_key: "VERCEL_TOKEN"}` | A Vercel project's environment variables (`type: "encrypted"`) for those environments |
| `cloudflare` | `{account: "<account id>", script: "<worker>", token_key: "CLOUDFLARE_API_TOKEN"}` | A Worker's secrets (`secret_text`) |
| `aws-ssm` | `{region, prefix: "/shop/production/", role, kms_key_id?}` (`role`: one of the project's AWS roles), or `access_key_id_key, secret_access_key_key` instead of `role` | Parameter Store `SecureString`s named `<prefix><name>` |
| `google-secret-manager` | `{project, prefix?, workload_identity_provider, service_account_email}`, or `service_account_key` instead of the two | one Secret Manager secret per key, `<prefix><KEY>`, each change a new version |
| `azure-key-vault` | `{vault, tenant_id, client_id, client_secret_key?}` (none: a federated credential) | one Key Vault secret per key (`_` becomes `-`) |
| `azure-devops` | `{organization, project, group, token_key}`, or `tenant_id, client_id, client_secret_key` instead of `token_key` | an Azure Pipelines variable group's variables, all secret |
| `aws-secrets-manager` | `{region, secret_name: "shop/production", role, kms_key_id?, replica_regions?: ["us-west-2", …]}`, or `access_key_id_key, secret_access_key_key` instead of `role` | one Secrets Manager secret: the environment's values as a JSON object, replicated to `replica_regions` |
| `search-inference` | `{cluster, endpoint, service, pin}` (made by roll search, see "roll search's inference endpoints") | one key: a roll search inference endpoint's `api_key` (`PUT _inference/{task}/{endpoint}/_update`) |
| `supabase` | `{project_ref, token_key}` | a Supabase project's Edge Function secrets |
| `cloudflare-pages` | `{account, project, environment: "production" \| "preview", token_key}` | a Pages project's environment variables, as `secret_text` |
| `azure-app-configuration` | `{store, label?, prefix?, tenant_id, client_id, client_secret_key?}` (none: a federated credential) | one App Configuration key-value per key, `<prefix><KEY>` under `label` |
| `vault-kv` | `{address, mount?, path, namespace?, token_key}`, or `role_id, secret_id_key, approle_mount?` instead of `token_key`; `ca_key?` | one Vault (or OpenBao) KV v2 secret holding the folder's keys |
| `aws-acm` | `{region, role}` (`role`: one of the project's AWS roles, by name); `keys: [KEY]` | one ACM certificate (`ImportCertificate`), re-imported to the same ARN on each rotation |
| `azure-keyvault-cert` | `{vault, certificate, tenant_id, client_id, client_secret_key?}` (none: a federated credential); `keys: [KEY]` | one Key Vault certificate (PEM import), a new version on each rotation |
| `cloudflare-cert` | `{zone, token_key}`; `keys: [KEY]` | one custom certificate on a zone, `PATCH`ed on each rotation |

### `github`

- The repo must be the GitHub repo of a roll repo on the project's canvas (connected through the
  App), checked when the sync is made and before every push, so a project can't write into a repo
  of another tenant that the App happens to reach. Without the App (`ROLL_GITHUB_APP_ID`…),
  creating one answers 400 and says the App isn't configured.
- Each value is encrypted for GitHub with the repo's (or the environment's) public key as a
  libsodium sealed box (`crypto_box_seal`: X25519, XSalsa20-Poly1305, nonce BLAKE2b-24(epk ‖ pk);
  `code_github::seal_secret`), then `PUT …/actions/secrets/{name}` or
  `PUT …/environments/{environment}/secrets/{name}`. Removed names are deleted (a 404 counts as
  done), if the sync made them.
- **Only secrets roll made**, as every sync ("Only what roll made" above): a secret of a name the
  sync didn't make (an org owner's `NPM_TOKEN`) is left alone, "an org secret of that name exists
  and roll didn't make it" (for a repo or environment, "a secret of that name exists in
  owner/name…"). Repo, environment, Dependabot and organization secrets alike. GitHub's names
  ignore case, so `db_url` and `DB_URL` in one sync are a 409.
- **The App's permissions:** repository "Secrets" (read and write) for a repo's and an
  environment's, "Dependabot secrets" for Dependabot's, and for an organization's, the
  organization permissions "Secrets" (`organization_secrets: write`) or "Dependabot secrets"
  (`organization_dependabot_secrets: write`): without them GitHub answers 403 and the push fails
  with it.
- GitHub's names are `[A-Za-z_][A-Za-z0-9_]*` and may not start with `GITHUB_`; a key that would is
  an error naming it (rename it or use `keys`/`prefix`), when the sync is made and at each push.
- `secrets: "dependabot"` writes a repository's Dependabot secrets (`PUT …/dependabot/secrets/{name}`,
  sealed to that key; no environment), what Dependabot's updates read for private registries.
- **An organization's secrets** (`org` in place of `repo`): `PUT /orgs/{org}/actions/secrets/{name}`
  (or `…/dependabot/secrets/{name}`), sealed to the organization's key, visible to the
  repositories `repos` names (1–100, by name, or `owner/name` of that organization; a
  comma-separated string in the form), sent as their ids. **An org secret reaches only the
  project's own repos:** `visibility` is `selected` (the default), and `all` or `private` is a 400,
  since they'd reach other teams' workflows and a canvas proves nothing about the rest of the
  organization. Every listed repository must be the GitHub repo of a roll repo the project's
  canvas stands for (`Workspace::trusts`, as a repo sync's), checked when the sync is made and at
  every push: one that left the canvas, or isn't trusted any more, drops out of every secret's
  repositories at the next push (`PUT …/secrets/{name}/repositories` for the names that didn't
  change), and is never pushed to. Removed names are deleted there as a repo's are. That call goes
  only when the list changed since the push that last set it (the sync keeps a digest of it), so a
  push of one changed key spends no call of the App's rate limit per unchanged secret.

### Platform credentials (`vercel`, `cloudflare`, `aws-ssm`, `aws-secrets-manager`, `google-secret-manager`, `azure-key-vault`, `supabase`, `cloudflare-pages`, `azure-app-configuration`, `vault-kv`)

A platform's own credential is never in the sync. The target names **keys of the sync's own
environment and folder** that hold it (`token_key`; for AWS `access_key_id_key` and
`secret_access_key_key`, an IAM user's key the team stores, not a roll bucket's managed key).
AWS, Google and Azure don't need one: see "Syncing without a cloud key".
They are resolved at each push, never pushed themselves (they're
left out of the synced keys, and `keys` can't list them), and never stored, logged or put in an
error. A credential key that isn't set, is empty or doesn't resolve fails the push with an error
naming it.

**Who chooses a credential.** A credential decides where a sync's values go: whose AWS account a
Secrets Manager secret is made in, which Vercel team a project name means, which CA a Vault or
Kubernetes sync's TLS trusts. So it's only what whoever may make the sync (`admin` on its folder)
chose, never what anyone who may write the key decided:

- It's a key of the sync's own environment and folder, set as a value: one imported (another
  project's export included) or inherited from a base fails the push ("comes from …"), and so
  does a reference (`${…}`), since whoever writes where it points would choose. Preview counts
  such a credential as missing.
- Its version is pinned (`cred_pins`: the secret's id and version, never a value) when the sync
  is made, edited or resumed, as the admin doing so sees it. A version written since counts only
  when its writer (`updated_by`, or for a linked key whoever linked it, whose link's rotations
  they chose) is a person, a token or the operator that may make the sync now; it's pinned at
  that push. A sync from before pins counts a version written before the sync was made.
- Any other version (a `write`-only token rotating `AWS_*`, a key-scoped rule, an answer to a
  secret request, a change request applied as its requester) pushes nothing: the sync pauses with
  `paused_why` naming the key and who changed it ("TOKEN, the vercel sync's credential, was changed
  by token:tok_…, who may not make this sync…"), audited once and sent as `sync.failed`, shown on
  Health (`sync_stopped`), until an admin resumes it (`PATCH …/syncs/{id}`), which pins what's
  there then. Infisical's App Connections and Doppler's integrations keep a platform credential
  as an admin-managed object for the same reason. The calls go to the platforms' fixed hosts (`api.vercel.com`, `api.cloudflare.com`,
`ssm.<region>.amazonaws.com`; `region` is `[a-z0-9-]`), with timeouts, no redirects and at most
1 MiB of an answer read; an error carries the platform's status and error code, never its message.

- **`vercel`**: changed names are upserted in batches of 50 (`POST /v10/projects/{project}/env?upsert=true`,
  the target's environments), as `type: "encrypted"`, or Vercel's `sensitive` (a value nobody,
  the team included, reads back; production and preview only). `sensitive` in the target chooses:
  `credentials` (the default: a name that says it's a credential, `*_TOKEN`, `*_SECRET`,
  `*_PASSWORD`, `*_KEY`…, not `*_URL` or `*_ID`), `all`, or `none`. A target with `development` in
  it takes no sensitive variable: `all` is refused there (400), and the default sends `encrypted`.
  (A key tagged `sensitive` in roll never syncs at all: only roll's runtimes get it. One tagged after
  a sync pushed it stays at the target with its last value, never pushed or deleted again, and
  Health says so: `sync_holds_sensitive`.) A removed name is looked up by id
  (`GET …/env`) and deleted (`DELETE /v9/projects/{project}/env/{id}`) only where every
  environment it serves is one of the sync's: a variable that also serves another environment is
  the team's own. `target` may also be a comma-separated string (the dashboard's form). Values are
  at most 64 KB.
- **`cloudflare`**: `PUT /client/v4/accounts/{account}/workers/scripts/{script}/secrets` with
  `{name, text, type: "secret_text"}` per changed name, `DELETE …/secrets/{name}` per removed one
  the sync made (a 404 counts as done). Values are at most 5 KB.
- **`aws-ssm`**: `PutParameter` (`SecureString`, standard tier, `KeyId` when `kms_key_id` is set;
  `Overwrite` only for a parameter the sync made, so `ParameterAlreadyExists` on another is the
  team's and left alone) and `DeleteParameter` (`ParameterNotFound` counts as done) over AWS JSON 1.1,
  signed with SigV4 by hand from s3-proto's primitives (no AWS SDK in rolld), as the project's AWS
  role (`role`, a session per push, its token signed too) or an IAM user's stored keys (exactly one
  of the two). `prefix` is a path
  that starts and ends with `/`, not under `/aws` or `/ssm`. A value over 4 KB is an error naming
  it.
- **`google-secret-manager`**: signs in through workload identity federation
  (`workload_identity_provider`, `service_account_email`; see "Syncing without a cloud key"), or
  with `service_account_key`, naming the key holding a service account's JSON key file: rolld signs
  a JWT with its private key (RS256, `ring`) and trades it at Google's token endpoint
  (`oauth2.googleapis.com`, never the `token_uri` the file names) for an access token. Then per
  changed key: `GET` the secret, create it when missing (labelled `managed-by=roll-secrets`,
  automatic replication), and `addVersion` with the value; per removed key, delete the secret only
  when it carries that label. A secret that exists without the label is someone else's: roll never
  writes to it. Errors carry Google's `error.status`, never an answer.
- **`azure-key-vault`**: rolld signs in as the app registration (client credentials at
  `login.microsoftonline.com`, scope `vault.azure.net`), with a client assertion from roll's issuer
  when the target has no `client_secret_key` (a federated credential: "Syncing without a cloud
  key"), else with its client secret from the key `client_secret_key` names, then per changed key: `GET` the secret (a name's `_` becomes `-`, since
  Key Vault allows only letters, digits and `-`, and roll's keys never hold a `-`), and `PUT` the
  value with the tag `managed-by=roll-secrets`; per removed key, delete it only when it carries the
  tag. A secret roll deleted earlier is kept by the vault's soft delete: setting it again recovers it
  first, once the deleted secret's tag shows it was roll's. Whether a secret is roll's must be known
  before anything is written or deleted: a refused read stops the push. One that exists without the tag is someone else's, never written. Errors carry Key Vault's
  `error.code`, never an answer.
- **`aws-secrets-manager`**: one secret holding the environment's values as a JSON object (what an
  app reads with one `GetSecretValue`), sent whole on each push, so a removed key is simply gone
  from it. `DescribeSecret`, then `PutSecretValue` on a secret roll created (tagged
  `managed-by=roll-secrets`) or `CreateSecret` (with that tag, and `KmsKeyId` when set); a secret
  that exists without the tag is someone else's, and roll never replaces it. Deleting the sync
  leaves the secret. Signed as `aws-ssm` is (`role` or stored keys; service `secretsmanager`); over
  64 KB of JSON is an error. `replica_regions` (a list, or a comma-separated string as the
  dashboard's form and `--target` send it; at most 32, never `region` itself) replicates the
  secret: `CreateSecret` makes it with `AddReplicaRegions`, and on later pushes roll's own secret
  gains the regions it lacks (`ReplicateSecretToRegions`) and loses the ones no longer listed
  (`RemoveRegionsFromReplication`). Replicas use each region's own Secrets Manager key (a KMS key
  belongs to one region). Leaving `replica_regions` out leaves the replicas as they are.

`supabase`, `cloudflare-pages`, `azure-app-configuration` and `vault-kv` call through rolld's
guarded client (`roll_net::PublicOnly`, no proxy, no redirects, timeouts, at most 1 MiB of an
answer read; private addresses only with `ROLL_CODE_WEBHOOK_ALLOW_PRIVATE`, as webhooks). Their
fixed hosts are `api.supabase.com`, `api.cloudflare.com`, `<store>.azconfig.io` and
`login.microsoftonline.com`, and every part of the target that goes into a host or a path is
checked strictly (a store name is 5–50 letters, digits and `-`, so nothing else reaches the host).
An error carries the status and the vendor's error code where it has one, never an answer.

- **`supabase`**, `{project_ref, token_key}`: a Supabase project's Edge Function secrets, through
  the Management API with a personal access token (`sbp_…`; fine-grained:
  `edge_functions_secrets_write`). Changed names are upserted in batches of 100
  (`POST /v1/projects/{ref}/secrets`, `[{name, value}]`); removed names, the ones this sync pushed
  before, go in one `DELETE` of the same path with their names. Functions read a new value at once,
  no redeploy. Supabase keeps `SUPABASE_` for the variables it injects (`SUPABASE_URL`…), so a key
  that would push as `SUPABASE_…` is refused when the sync is made (and named if one is added later):
  leave it out with `keys`, or set a `prefix`. Supabase answers errors as a message without a code,
  so its errors carry the status alone.
  ```sh
  roll secrets -e production syncs add supabase --target project_ref=abcdefghijklmnopqrst \
    --target token_key=SUPABASE_ACCESS_TOKEN
  ```
- **`cloudflare-pages`**, `{account, project, environment, token_key}`: a Pages project's
  environment variables for `production` or `preview` (its two environments), for builds and Pages
  Functions. One `PATCH /client/v4/accounts/{account}/pages/projects/{project}` per push sets
  `deployment_configs.{environment}.env_vars`: changed names as `{type: "secret_text", value}`,
  removed ones (pushed by this sync before) as `null`, which is how Cloudflare deletes a variable;
  every other variable stays as it is. The token is handled as `cloudflare`'s (a key holding an API
  token, with Pages Write), and errors carry Cloudflare's error codes. A value is at most 5 KiB. A
  change reaches the next deployment.
  ```sh
  roll secrets -e production syncs add cloudflare-pages --target account=023e105f4ecef8ad9ca31a8372d0c353 \
    --target project=shop-web --target environment=production --target token_key=CLOUDFLARE_API_TOKEN
  ```
- **`azure-app-configuration`**, `{store, label?, prefix?, tenant_id, client_id,
  client_secret_key}`: one key-value per key in an App Configuration store, named `<prefix><KEY>`
  (`shop:DB_URL`), under `label` (no label by default). rolld signs in as `azure-key-vault` does
  (client credentials at `login.microsoftonline.com`, a client assertion from roll's issuer when
  there's no `client_secret_key`), for the scope `https://<store>.azconfig.io/.default`; the app registration needs App Configuration Data Owner on
  the store. Per changed key: `GET /kv/{key}?label=…`, then `PUT` the value tagged
  `managed-by=roll-secrets` (API `2023-11-01`); per removed key, `DELETE` it only when it carries
  the tag. A key-value that exists without the tag is someone else's: roll never writes to it, and
  a refused read stops the push. A key-value is at most 10 KB. Errors carry App Configuration's
  problem `type` (`key-locked`) or Entra's `error`. **Values are plain key-values.** App
  Configuration's own guidance is to keep secrets in Key Vault and reference them from the store
  (Key Vault references); roll writes the values themselves, which suits configuration and
  non-critical values read through the store. For secrets, sync to Key Vault with `azure-key-vault`
  and add references to those secrets in the store.
- **`vault-kv`**, `{address, mount?, path, namespace?, token_key | role_id + secret_id_key,
  approle_mount?, ca_key?}`: one secret on a HashiCorp Vault or OpenBao KV v2 mount (`secret` by
  default) holding the folder's keys, written whole on each push
  (`POST {address}/v1/{mount}/data/{path}` with `{"data": {…}}`), so a removed key is simply left
  out of the next version. The address is the team's own server, fetched like a webhook: a public
  `https://` URL (`PublicOnly`, no redirects), trusting the CA in `ca_key` (PEM, a key of this
  environment and folder) when the server's certificate isn't publicly trusted. It signs in with a
  token (`token_key`) or AppRole (`POST /v1/auth/{approle_mount}/login` with `role_id` and the
  secret id in `secret_id_key`); `namespace` goes as `X-Vault-Namespace` (Vault Enterprise, HCP).
  Before writing, roll reads the secret's metadata: a new secret is marked with the custom metadata
  `managed-by=roll-secrets` first, and one that exists without that mark is someone else's, which
  roll never replaces. The policy it needs: `create`, `update` on `{mount}/data/{path}`, and
  `read`, `create`, `update` on `{mount}/metadata/{path}`. Vault's errors are messages, so roll's
  carry the status alone. The synced values come to at most 512 KiB as JSON.
  This is the way off Vault one service at a time: move a folder's values into roll (`roll secrets
  import --from vault`), sync them to a path of roll's own, point the service at that path, and
  later at roll itself (`roll run`, the SDKs) whenever it suits; Vault keeps serving current values
  until then. A secret Vault's own tooling made is never touched: a sync writes only to its own.
  ```sh
  roll secrets -e production syncs add vault-kv --target address=https://vault.example.com:8200 \
    --target path=shop/production --target role_id=db02de05-fa39-4855-059b-67221c5c2f63 \
    --target secret_id_key=VAULT_SECRET_ID
  ```

### Syncing without a cloud key

The syncs that write into a cloud's own secret store would otherwise hold the most sensitive
credential of all: a key that can write the customer's production secrets, which leaks, expires
and needs rotating. They don't need one. As Vault 2.x's secrets sync destinations do, a sync signs
in through the cloud's own federation, and no cloud key is stored in roll:

| Kind | Signs in as | Instead of |
| --- | --- | --- |
| `aws-ssm`, `aws-secrets-manager` (and `aws-acm`) | `role`: one of the project's AWS roles (`…/aws-roles`), assumed for each push | `access_key_id_key`, `secret_access_key_key` |
| `google-secret-manager` | `workload_identity_provider` and `service_account_email`: roll's issuer's token, exchanged at Google's STS, then the service account impersonated (`generateAccessToken`) | `service_account_key` |
| `azure-key-vault`, `azure-app-configuration`, `azure-keyvault-cert` | `tenant_id` and `client_id` with no `client_secret_key`: a federated credential on the app registration, roll's issuer's token as the client assertion (`urn:ietf:params:oauth:client-assertion-type:jwt-bearer`) | `client_secret_key` |

- **The token.** For Google and Azure, roll's OIDC issuer (`<rolld's public URL>/v1/secrets/oidc`,
  as "GCP and Azure" links use it) signs a token for each push whose `sub` names the project and
  the sync, `roll-secrets:<project>:sync:<id>` (claims `project` and `sync` too), with the
  provider's resource name or `api://AzureADTokenExchange` as `aud`, living five minutes. The trust
  names that subject, so it trusts that one sync and nothing else of the project's. The sync's
  answer and `GET …/syncs` show it as `subject`. An AWS role trusts the project, as it does for
  `aws-acm` and dynamic links (`roll-secrets:<project>`, or the project's ExternalId, proved when
  the role is registered); its session for a sync is named `roll-sync-<id>` in CloudTrail. Give a
  sync a role of its own to scope it to that sync's parameters or secret.
- **Only in memory.** The cloud's access token (or the role's session) is made for one push, used
  for it and dropped: it's never stored, logged, audited or put in an error.
- **Never for an untrusted environment.** A sync that signs in as the project (a role, or roll's
  issuer) can't be made in, or push from, an untrusted preview environment (400): code nobody
  vetted never acts as the project in a cloud.
- **A loose trust is refused.** Making a Google or Azure sync without a key first asks the cloud to
  exchange a token for a made-up project's sync: it must be refused definitely (`invalid_grant`,
  `PERMISSION_DENIED`, `AADSTS70021`…), or the sync isn't made (a trust that takes any of roll's
  tokens would let another tenant's sync write there). A timeout or an outage proves nothing, so
  the sync isn't made then either: try again.
- **The order.** The sync's id is in its subject, so: make the sync, read its `subject` (the
  dashboard shows it under the sync), add that subject to the cloud's trust, then **Run now**.
  Until then its pushes fail with an error naming the issuer and the subject to trust.
- **Health** lists every sync that still signs in with a stored cloud key (`stored_cloud_key`, a
  recommendation): make it again without the key, then delete the key.

**AWS.** Register a role whose trust names roll's issuer for the project (`roll secrets aws-roles
add parameters arn:aws:iam::123456789012:role/roll-parameters --oidc`, or by ExternalId: see
"AWS"), with permissions on the sync's parameters or secret only, then name it in the sync:

```json
{
  "Version": "2012-10-17",
  "Statement": [{
    "Effect": "Allow",
    "Principal": { "Federated": "arn:aws:iam::123456789012:oidc-provider/roll.example.com/v1/secrets/oidc" },
    "Action": "sts:AssumeRoleWithWebIdentity",
    "Condition": { "StringEquals": {
      "roll.example.com/v1/secrets/oidc:aud": "sts.amazonaws.com",
      "roll.example.com/v1/secrets/oidc:sub": "roll-secrets:prj_0123456789abcdef"
    } }
  }]
}
```

```sh
roll secrets -e production syncs add aws-ssm --target region=eu-west-1 \
  --target prefix=/shop/production/ --target role=parameters
roll secrets -e production syncs add aws-secrets-manager --target region=us-east-1 \
  --target secret_name=shop/production --target role=secrets --target replica_regions=us-west-2,eu-west-1
```

**Google.** A workload identity pool provider that trusts roll's issuer, and the service account
the sync impersonates (`roles/secretmanager.admin` on the project) letting exactly the sync's
subject use it:

```sh
gcloud iam workload-identity-pools create roll --location=global
gcloud iam workload-identity-pools providers create-oidc roll --location=global \
  --workload-identity-pool=roll --issuer-uri=https://roll.example.com/v1/secrets/oidc \
  --attribute-mapping=google.subject=assertion.sub \
  --attribute-condition="assertion.sub.startsWith('roll-secrets:prj_0123456789abcdef:sync:')"
roll secrets -e production syncs add google-secret-manager --target project=shop-prod \
  --target workload_identity_provider=projects/123456789/locations/global/workloadIdentityPools/roll/providers/roll \
  --target service_account_email=roll-sync@shop-prod.iam.gserviceaccount.com
# the sync's subject, from its answer:
gcloud iam service-accounts add-iam-policy-binding roll-sync@shop-prod.iam.gserviceaccount.com \
  --role=roles/iam.workloadIdentityUser \
  --member=principal://iam.googleapis.com/projects/123456789/locations/global/workloadIdentityPools/roll/subject/roll-secrets:prj_0123456789abcdef:sync:syn_0123456789abcdef
```

`workload_identity_provider` may be `projects/…` (as Google's own tools write it) or the full
`//iam.googleapis.com/projects/…`; the token's `aud` is the full one, the provider's default.

**Azure.** A federated credential on the app registration for the sync's subject (Key Vault
Secrets Officer on the vault, App Configuration Data Owner on the store, or Key Vault Certificates
Officer for `azure-keyvault-cert`):

```sh
roll secrets -e production syncs add azure-key-vault --target vault=shop-prod \
  --target tenant_id=contoso.onmicrosoft.com --target client_id=00000000-0000-0000-0000-0000000000aa
az ad app federated-credential create --id 00000000-0000-0000-0000-0000000000aa --parameters '{
  "name": "roll-sync-shop-prod",
  "issuer": "https://roll.example.com/v1/secrets/oidc",
  "subject": "roll-secrets:prj_0123456789abcdef:sync:syn_0123456789abcdef",
  "audiences": ["api://AzureADTokenExchange"]
}'
```

### `render`, `netlify`, `fly`, `railway`, `heroku`, `digitalocean`, `circleci`, `bitbucket` and `terraform-cloud`

- **`render`**, `{service, token_key}`: a Render service's own environment variables (not a linked
  environment group's). A changed key is set (`PUT /v1/services/{id}/env-vars/{key}`), a removed one
  deleted; the key holding an API key is a secret of this environment and folder.
- **`netlify`**, `{account, site, context?, token_key}`: a Netlify site's variables, one deploy
  context's values (`all` by default; `production`, `deploy-preview`, `branch-deploy`, `dev`). A
  changed key sets that context's value (or creates the variable with it), a removed key deletes
  the variable.

- **`fly`**, `{app, token_key}`: a Fly.io app's secrets through Fly's GraphQL API, as flyctl sends
  them (`setSecrets` for changed keys, `unsetSecrets` for removed ones; a macaroon deploy token goes
  as `FlyV1 …`, anything else as `Bearer …`). Setting secrets makes a release, as `fly secrets set`
  does.
- **`railway`**, `{project, environment, service?, token_key, token_kind?}`: a Railway service's
  variables in one environment (the environment's shared variables without `service`), through its
  public GraphQL API (`variableCollectionUpsert`, `variableDelete`). The token is a project token
  (`Project-Access-Token`) by default, or an account token with `token_kind: "account"`.
- **`circleci`**, `{project: "gh/acme/web", token_key}`: a CircleCI project's environment variables
  (`POST …/project/{slug}/envvar` per changed name, `DELETE` per removed one, `Circle-Token`).
  CircleCI keeps no tag on a variable, so only names this sync pushed before are ever removed.
- **`bitbucket`**, `{workspace, repo, environment?, token_key}`: a repository's Pipelines variables,
  or one deployment environment's (its uuid), all secured. The sync lists them for their uuids
  (following `next` only on Bitbucket's API host), then `PUT`s an existing one, `POST`s a new one and
  `DELETE`s a removed one.
- **`terraform-cloud`**, `{workspace_id, category?, token_key}`: a Terraform Cloud workspace's
  variables (`category` `env`, the default, or `terraform`), all `sensitive`, over its JSON:API
  (`…/workspaces/{id}/vars`). Terraform Cloud keeps no tag on a variable, so roll describes its own
  as `managed by roll secrets` and never writes to or deletes one without that description.
- **`digitalocean`**, `{app, component?, token_key}`: an App Platform app's environment variables,
  app-wide or one component's (a service, worker, job, function or static site, by name). The sync
  reads the app spec, replaces only the keys it pushes (as encrypted `SECRET`s, run and build time),
  drops the keys it removes, leaves every other variable as it came (already-encrypted values go
  back unchanged), and puts the spec back. Updating the spec redeploys the app.
- **`heroku`**, `{app, token_key}`: a Heroku app's config vars, in one `PATCH /apps/{app}/config-vars`
  per push (changed names with their values, removed ones as `null`). A failure names Heroku's error
  `id`, never the answer, which echoes the vars.

Like Vercel's, they use the platforms' fixed API hosts, and a GraphQL answer's `errors` fail the
push by code, never with a value.

### `gitlab`

A GitLab project's CI/CD variables in one environment scope, `{project, environment_scope?,
token_key, base_url?}`: the project's id or `group/project`, the scope (`*` by default), the key of
this environment and folder holding an access token with the `api` scope, and a self-managed
instance's public URL (gitlab.com by default; fetched like a webhook, `PublicOnly`). A changed key
is updated in that scope, or created; a removed one is deleted. Values are raw (no `$` expansion),
and masked when GitLab can mask them (8 characters or more, no spaces), so they stay out of job logs.

### `azure-devops`

An Azure DevOps variable group's variables, `{organization, project, group}` (`dev.azure.com/acme`,
its project's name or id, the group's name), all pushed as secret variables, which pipelines that
link the group read (`variables: [{ group: shop-production }]`; a script gets a secret only
through its step's `env:`, as Azure Pipelines does for every secret). It signs in one of two ways:

- `token_key`: the key holding a personal access token with **Variable Groups (Read, create, &
  manage)**, sent as Basic auth;
- `tenant_id`, `client_id` and `client_secret_key`: a Microsoft Entra service principal (client
  credentials at `login.microsoftonline.com`, for Azure DevOps' own resource
  `499b84ac-1321-427f-aa17-267ca6975798`), as `azure-key-vault` signs in. Microsoft is phasing
  personal access tokens down for automation; the principal has to be a user of the organization
  with the Administrator role on the group (Pipelines → Library → the group's Security).

```sh
roll secrets -e production syncs add azure-devops --target organization=acme --target project=shop \
  --target group=shop-production --target token_key=AZURE_DEVOPS_PAT
```

Each push finds the group by name (`GET …/{project}/_apis/distributedtask/variablegroups?groupName=`,
the one whose name matches exactly) and puts it back whole (`PUT …/{organization}/_apis/distributedtask/variablegroups/{id}`,
API 7.1), since Azure's update replaces every variable at once: every key this sync manages is
set with its value and `isSecret: true` (all of them on each push, never a secret without its
value), removed ones (keys this sync pushed before) are dropped, and the group's plain variables go
back as they came, its description and project references too. **Give the sync a group of its
own**: Azure never returns a secret variable's value, so a secret roll doesn't manage couldn't be
written back as it was, and a group holding one is refused, naming it, rather than risk clearing
it. Azure's variable names are case-insensitive, and so is the match. Roll creates no group: one that doesn't
exist fails the push (create it in Pipelines → Library), and so does one linked to a Key Vault
(sync to the vault instead). A key named with a prefix Azure Pipelines keeps for itself
(`endpoint`, `input`, `secret`, `path`, `securefile`, any case: `SECRET_KEY` too) never reaches a
task, so it's an error naming it: leave it out with `keys`, or set a `prefix`.

`organization` is 1–50 letters, digits and `-`; `project` up to 64 letters, digits, spaces and
`-_.`; `group` up to 128 characters without `*` (Azure's filter takes it as a wildcard). Calls go
only to `dev.azure.com` (and `login.microsoftonline.com`), through the guarded client:
`PublicOnly`, no redirects, at most 1 MiB of an answer, timeouts. Errors carry Azure's status and
`typeKey`, never an answer. A refused token answers with a sign-in page (203), which the error
says. Two writers can race: something that edits the group between roll's read and its write
loses that edit (Azure's API has no precondition to send); the next push sets roll's keys again.

### `kubernetes`

One Secret in a cluster, `{server, namespace, secret, token_key, ca_key?}`: the API server's
public `https://` URL (fetched like a webhook: `PublicOnly`, no redirects), the namespace and the
Secret's name, and the keys of this environment and folder holding a service account token (with
`create`, `get` and `update` on that Secret) and, optionally, the cluster's CA in PEM. Each push
writes the Secret's `data` as exactly the synced keys (removed ones are gone), labelled
`app.kubernetes.io/managed-by=roll-secrets` and annotated with the project, environment and
folder. roll never replaces a Secret without that label, so it can't clobber one of the team's own.
The synced values must fit a Secret's 1 MiB. Pods read it as usual (`envFrom.secretRef`); a pod
restart or a reloader picks up a change.

#### Pulling instead: External Secrets Operator

A cluster whose API server isn't public (a private EKS endpoint, a cluster on a private network)
can pull instead, with [External Secrets Operator](https://external-secrets.io)'s webhook
provider: the cluster calls roll, and roll never calls the cluster.
`roll secrets -e production [--path /api] kubernetes [--namespace shop] [--url https://…] | kubectl
apply -f -` makes a token for the environment and folder and prints all three objects below; the
dashboard's Export menu has the same ("External Secrets Operator…", the manifests shown once). One
`SecretStore` per project serves a whole environment (`dataFrom`) and single keys (`data` with
`property`). For a tokenless setup, roll's own operator (#36) pulls with the cluster's
identity instead; this is for clusters that already run ESO for their other managers:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: roll-token
  labels:
    external-secrets.io/type: webhook   # ESO reads only labelled Secrets
stringData:
  token: rlt_…                          # roll secrets -p shop tokens create k8s --for-env production
---
apiVersion: external-secrets.io/v1
kind: SecretStore
metadata:
  name: roll-shop
spec:
  provider:
    webhook:
      url: "https://roll.example/v1/secrets/projects/prj_…/environments/{{ .remoteRef.key | urlquery }}/values?dynamic=false&strict=1"
      headers:
        Authorization: "Bearer {{ .auth.token }}"
      result:
        jsonPath: "$.values{{ with .remoteRef.property }}.{{ . }}{{ end }}"
      secrets:
        - name: auth
          secretRef:
            name: roll-token
---
apiVersion: external-secrets.io/v1
kind: ExternalSecret
metadata:
  name: shop-production
spec:
  refreshInterval: 1h
  secretStoreRef: { name: roll-shop, kind: SecretStore }
  target: { name: shop-production }
  dataFrom:
    - extract: { key: production }        # every key; or data: [{secretKey: url, remoteRef: {key: production, property: DATABASE_URL}}]
```

- The token is a project token for the environment (`--for-env`); each refresh is one audited read
  by it (`secrets.export`), so a short `refreshInterval` fills the audit log.
- A folder is `&path=/api` on the store's URL (a store per folder).
- `dynamic=false`: ESO can't renew a lease, so a dynamic key would be a new credential on every
  refresh that lapses on its own. With it, a dynamic key is left out (named in `dynamic`); link it
  as `managed` (one credential roll rotates) or `live` instead, which ESO's next refresh follows.
- `strict=1`: a key that doesn't resolve (a reference to a key that's gone, a live link whose
  resource doesn't answer) fails the whole read with 409 `unresolved`, naming the keys. ESO keeps
  the Secret it has and marks the ExternalSecret not synced, instead of writing an empty value
  over a working one. Dynamic credentials such a read issued are revoked with it.
- `urlquery` on the key: whoever may make an ExternalSecret can't add their own query
  (`staging/values?dynamic=true&x=`) to the store's URL.
- Checked against ESO 2.15 on k3s 1.33: `dataFrom` and `data` from one store, and a change in roll
  reaching the Secret on the next refresh.

### `webhook` and `notify`

Both POST JSON to a public HTTPS `url` the creator chose: fetched through the `PublicOnly` resolver,
a literal private host refused, no redirects, 15 s timeout, at most 64 KiB of the answer read (and
ignored). Any 2xx is success. `ROLL_CODE_WEBHOOK_ALLOW_PRIVATE` (local development only) allows
`http` and private addresses.

#### A local fake for every platform

`ROLL_SECRETS_SYNC_FAKE=http://127.0.0.1:<port>` (local development only, like
`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE`) sends every sync to one fake on this machine, so the dashboard's
Syncs tab (create, run, delete) can be driven with nothing leaving it.
- Every sync target's outside host (GitHub's API, Vercel, Cloudflare, AWS (ACM, SSM, Secrets
  Manager), Azure's login and Key Vault, Google, the rest, and a `webhook` or `notify` URL) is
  replaced by the fake's scheme, host and port. The provider's path and query stay as they are, and
  `x-roll-sync-host` names the host the request was for (not on GitHub's calls, which take the fake
  as roll's GitHub App's API base), so one fake can answer them all. Nothing else roll calls
  (audit sinks, OIDC issuers, links' products) changes.
- Only a loopback URL with a port is taken: `http(s)://127.0.0.1:<port>`, `[::1]:<port>` or
  `localhost:<port>` (read as `127.0.0.1`), with nothing after the port. Anything else stops rolld
  at startup with an error saying so, so it can never point a real deployment's syncs at another
  machine.
- Never silent: rolld logs a warning at startup, and every project's Health has a serious
  `syncs_faked` finding while it's set.

Each sync of these kinds has a **signing secret** (`whsec_…`), made when the sync is created, shown
once in the answer, and stored sealed with the project's data key. Every request carries:

```
X-Roll-Sync: syn_…
X-Roll-Timestamp: <unix seconds>
X-Roll-Signature-256: sha256=<hex HMAC-SHA256(secret, "<timestamp>.<body>")>
X-Roll-Delivery: dlv_<32 hex>   (the same on every retry of this delivery)
```

It's the scheme of every roll webhook (roll code's, roll-access's audit sinks), so one receiver
verifies them all.

- `webhook` body: `{sync, project, environment, path, digest, at, changed, removed, context,
  sealed}`. `sealed` is a `roll-seal-v1` box (see "Runtime resolve") to `recipient` of the JSON
  object of every synced name and value; `context` is `roll-secrets-sync:<sync id>`. Only the
  holder of the recipient's secret key reads the values, so a team can write a sync for any
  platform without roll knowing it.
- `notify` body: `{sync, project, environment, path, digest, changed_keys, removed_keys, at}`. No
  value, sealed or not, and nothing is resolved or revealed for it: a deploy hook ("redeploy when
  production's secrets change"). Its push reads the folder's rows (`read` for its maker; making it
  still takes `admin`), stamps each key from its id, version, fingerprint and link, and resolves
  no reference and calls no live link: a key whose reference wouldn't resolve still notifies.

## Governance

### Access

The roll-wide permission model (docs/permissions.md, `crates/roll-access`, branch
`feature/roll-mcp`) decides who may do what: rolld's gate classifies each request by its route
pattern and method into the product `secrets`, a resource (`{project, environments, paths, keys}`)
and one action:

| Action | Routes |
| --- | --- |
| `read` | names, metadata, versions, history, compare, folders, imports, exports (listing), what's shared with the project, requests, links, leases, required keys, listing syncs, insights, the audit log |
| `reveal` | `…/values`, `…/secrets/{key}/value`, `…/secrets/{key}/totp`, `…/versions/{v}/value`, `…/requests/{id}/values`, `…/resolve`, renewing a lease (whoever could read the credential), creating a one-time share (how a value leaves roll) |
| `write` | set, batch changes, rotate, rollback, promote, folders, imports (a project's own), create an environment, open or apply a request |
| `delete` | a secret, an environment, ephemeral environments by label, a lease |
| `admin` | rename or reorder environments, protection and approval policy, reviewing a request, syncs (create, delete, run), tokens and identities (listing too), audit sinks, revoking another's one-time share, exports (sharing a folder with another project), imports from another project, purge and retention, required keys (setting), making a trusted preview |

`POST /v1/secrets/login` (workload identities, and machines' `/login/bootstrap` and `/login/refresh`)
and the one-time share links (`/v1/secrets/shares/…`) are public: the OIDC token, the bootstrap token
or machine credential, or the key in the link, is the credential.

Values are returned only by the `reveal` routes, so the gate can classify a request without reading
its body. A route that touches a second resource (the source of a promote, a reference into another
environment, a path inside a batch) checks it in process through the same evaluator. The rules
that follow from it:

- **Nothing reaches an environment its caller can't read.** A reference, an import and an ephemeral
  environment's base each show through only where the caller may read (for a listing) or reveal
  (for values) the other environment. Making an ephemeral environment needs `reveal` on its base.
- **Links are an admin's choice.** A link reaches a resource's credentials as the operator, so
  setting one (or promoting one) needs `admin` in that environment, and so does rotating a
  resource's own credential (`live` links: it affects every environment that links it). A link
  works only while its resource is on the project's canvas, checked on every read, issue and
  rotation.
- **Protected environments.** Changing what one imports, or what a folder under a change policy
  imports (`PUT …/imports`), changes what it resolves to without a change request, so it decides
  for its approvers, like its policy: a standing admin's from their signed-in session or the
  operator's token (403 for a time-boxed elevation, D16; 403 `needs_session` for any token, an
  admin's too, and for a call through roll's MCP server). The imports are bound to who set them
  (`imports.created_by`, their person) and count on every read only while that person is still an
  admin there on their standing role: an admin removed or demoted, or an account that can't sign in,
  ends what they chose at once (its keys stop resolving through it, and the folder's digest moves).
  Imports set before this, or where nothing was protected, keep counting as they are. A source
  folder still needs `reveal` from whoever names it (another project's: shared with this one, and
  `admin` here). Checks and sandboxes resolve as a consumer that may not touch any protected
  environment, so none reaches them through a reference, an import or a base either.
- **Folders.** A caller limited to some folders sees only their changes, change items, requests,
  audit rows and the leases of their secrets.
- **Keys.** A rule with `keys: ["STRIPE_KEY"]` (docs/permissions.md, "Secrets' keys") reaches
  only those keys of its folders: one key's routes (its value, versions, TOTP code, set, delete,
  rotate, hosts, purge) at that key, and a folder's list, values (`roll run`, an export, `?seq=`),
  resolve and batch of changes key by key: those keys alone, and a batch naming another is
  refused with its name. Its digest and a watch's delta are worked out over those keys too, so a
  keyed token watches: the digest hashes only the keys it reaches (here, in what imports and the
  base show through, and in what their references read), the required keys among them and the
  rules about them, so a write to any other key never moves it, and it's computed for that
  caller each time (never kept beside or taken from another reader's). Where every rule about
  secrets names its keys (`Grants::key_names`), only those keys' rows are read, each by its key:
  about 0.15 ms a digest however large the folder (a whole-folder read was 0.9 ms for 220 keys and
  11 ms for 2,200, on every watcher's wake), and its time tells nothing of the other keys.
  `roll run --watch`,
  `roll secrets render --watch`, `roll secrets agent` and the SDKs' watches use it as they are.
  A `.env` import or diff, a promote, health and leaks stay the folder's (403), and that 403 says
  why when a keyed rule would reach the folder key by key: "this token reaches only some keys of
  production:/api; a diff reads the whole folder, so it needs a rule without keys" (the folder,
  never a key; `roll_auth::scope::keys_only`, from the gate and from `Caller::need`).
  `Scope::key` and `Scope::by_key` carry it to `Grants::allows`;
  `access::reaches` asks it per key, and `Grants::limits_keys` skips that for every other caller.
  `roll secrets tokens create … --key STRIPE_KEY` makes one. (Encryption keys and CAs are another
  thing: `{id, index}`, below and in [Certificates](#certificates).)
- **Fingerprints** are shown only to a caller who may reveal the value: a reader or a writer could
  otherwise test guesses against values it can't read (write a guess to a key it may write, and
  compare). It is one rule, decided key by key (a rule limited to some keys shows theirs alone),
  wherever one appears: a key's row in the list and its grid cell, its versions, a change's items
  and snapshot, a change request's items, and the answer to a write (a writer who may not reveal
  gets `from_fp` and `to_fp` as `null` for its own change too). Compare says `hidden` for a key
  the caller may not reveal on both sides. A sensitive key's fingerprints show to nobody, and
  aren't written into a change's or a request's diff at all. Nothing else answers one: events,
  the audit log and exports carry names and versions only, and a digest (`…/digest`, readable
  without `reveal`) is a hash over keys' versions and links, with no stored value's fingerprint
  in it.
- Token scopes name environments by slug: a token for `pr-117` reaches a new `pr-117` made after the
  old one was deleted (it needs `reveal` on the new one's base to make it).

rolld's gate decides each request from the route (roll-access's catalogue). The checks it can't
make from the request alone (a second environment, a path inside a batch, each finding of a
filtered answer) go through one trait in `crates/roll-secrets/src/access.rs`, which every caller
carries:

```rust
pub trait Grants: Send + Sync + Debug {
    fn allows(&self, action: Action, at: &Scope<'_>) -> bool;     // may they, here
    fn project(&self) -> Option<&str>;                            // the one project they're limited to
    fn untrusted(&self) -> bool;                                  // code nobody vetted
    fn reads_code(&self, project: &str, repo: &str) -> bool;      // health's code check
}
```

It is the operator (`Everything`), a roll-access grant (`GrantGrants`, for `rlt_…` tokens and
`rlo_…` OAuth connections: `ask` inside the product is a no). A project's token is such a grant
with one secrets rule (`POST /v1/access/tokens`), and a workload identity's login is a `workload` grant.

Secrets accepts the operator (`roll_auth::Operator`, or any request when rolld has no operator
token), signed-in people on the projects they're members of, as their role allows (below, and
docs/members.md), and roll-access's grants: there is one
permission system (docs/permissions.md). A token for CI or a service is a roll token (`rlt_…`)
with one rule on the project's secrets (environments or all, folder prefixes or all, the actions
above), an optional expiry and client addresses (up to 20 addresses or CIDRs; from anywhere else
it's refused), made through `POST /v1/access/tokens`: `roll secrets tokens create … --allow-ip
203.0.113.0/24`, or the project's Access tab, which lists them from `GET
/v1/access/tokens?product=secrets&resource=<project>` (one at a time: the list also holds tokens
made in the access builder, so nothing here revokes them in bulk). The API reads a rule without
`environments` as every environment and a grant without `expires_at` as one that never expires
(unless roll's token policy requires one), so both clients always send them: the CLI one
environment (`--for-env`, else the directory's own, never a protected one unless named) and 90
days, with `--all-environments` and `--no-expiry` only when asked; the Access tab's form starts from
`development` (else the first unprotected environment) and 90 days. roll-access stores them hashed,
looks them up on every request and never caches them; OAuth connections (`rlo_…`) reach secrets
the same way. rolld's gate classifies each request, and secrets asks the same `Grant` for every
second check (`GrantGrants`); a read of the project as a whole (its environments' names, health,
findings) takes part for a rule limited to some environments or folders, answering only what it
reaches. An identity can be pinned to client addresses too: a login from elsewhere is refused, and
the token it gets carries the same list.

#### People (signed-in accounts)

Someone signed in to roll (docs/accounts.md) who isn't an admin reaches the secrets of the
workspace projects they're a **member** of, as their role there allows (docs/members.md; an
admin's session is the operator): rolld's gate decides their request from their session's grant
(`GrantKind::Session`: their memberships' rules, built on every request) exactly as a token's, and
secrets' second checks ask the same grant (`GrantGrants`). A project they aren't in answers 404 as
the workspace does (sharing a folder with a project they can't see is refused the same way as with
one that doesn't exist). Search, findings and `health --all` keep only what they may read. The
audit log names the person by user id (`usr_…`), and their personal overrides are theirs (an
admin's too: by their `usr_…`, never the operator account's), read and set from their session
or a client they signed in (`rlo_…`), never through a token they made (`rlt_…`). The
deployment key's state (`GET /v1/secrets/health`) is the operator's.

| | viewer | developer | admin and owner |
| --- | --- | --- | --- |
| names, versions, history, audit log | yes | yes | yes |
| values (`reveal`) | no (D2) | in its environments: by default every one without a protection policy and never `production` (protected or not), production only when named (D3) | everywhere (D4) |
| set, change, rollback, promote into | no | in its environments; a protected one that asks for approvals takes a change request | yes; the same change request where approvals are asked |
| delete; protection, approvals, syncs, links, tokens, identities, sinks | no | no | yes |
| review a change request | no | no | yes, or when named as an approver |

Approvers may name roles beside principals (`role:admin`, `role:owner`): a member with that role
in the project then counts. Approvals count as their approvers are **when the request is
applied**, looked up again then: one who left the project, or no longer has `admin` where the gate
is, doesn't. A token's approval counts while roll-access still has its grant and the grant allows
`admin` there (a person's own token within their session now): a revoked token's, or a demoted
person's token's, doesn't. A workload identity's login's counts while its own rule and its
maker both reach `admin` there. An admin account's review is recorded as the person (`usr_…`),
so it counts while they're still an admin (or their session has `admin` there); only the
operator's own (`ROLL_ADMIN_TOKEN`, no session) is recorded as `operator` and counts as
recorded. An approver list names an admin by their `usr_…` (or a role), not as `operator`.
Reviewing is itself a person's signed-in call (or the operator's token): any other token, and a
call through roll's MCP server, gets 403 `needs_session`, asked by `review_request` as well as at
the gate, so the tokens' and logins' approvals above are ones recorded before that.

Approvals are counted **per person**, and kept from the request's author by person: a request
and each review record the person behind their principal (`person`: a session's user, an admin
account's, a person's own token's owner, a workload identity's maker, the person a value
request's answer acts as), else the principal (a consumer, a sync); never a token standing in for
a person. A person's session and their own tokens are one approver, so one admin can't meet
`approvals: 2` alone, approve their own request with their own token, or approve twice (a second
review replaces the first); two admin accounts are two approvers, and one can review the other's
request. **A review needs a person's signed-in session** (or the operator's own token): any
other token, a person's own, `roll login`'s, an agent's MCP connection or a workload's, gets 403
`needs_session` from roll-access's gate with the dashboard page to review it in (`url`; `roll
secrets requests approve` prints it), so no agent approves what it holds a token for. **So does
deciding who must approve, or skipping them**: changing an environment's protection, approvals,
approvers or notify URL (`PUT …/policy`), a folder's policy (`PUT`/`DELETE …/folder-policies`),
and applying or rolling back without approval (`bypass`); and, by the same functions, a restore
that carries any of them or a break-glass list, a break-glass list (`PATCH …/projects/{project}`)
and renaming an environment (rules name it by slug). Each is a standing admin's own call
(D16: a time-boxed elevation does the work, so an elevated admin can't drop production's approvals,
write, and put them back) from their signed-in session or the operator's token: any other token
gets 403 `needs_session` (from the gate for the policies, with `url`; from roll secrets for a
bypass and the rest, which roll secrets asks in the functions that make each change, so every
path to one asks it, its message naming the page), as does a call through roll's MCP server even
on the person's own session (an agent would be acting through their open session: the gate refuses
it for the policies, roll secrets for the rest, from roll-access's mark on the request), and an
elevated admin's session gets 403. The same
goes for agents' requests: a request a person's MCP connection or
token proposes is theirs, so **another person approves it**; the one who connected the agent can't
(an admin can apply it with bypass, audited). There's no self-approval setting. Requests and
reviews from before this keep no `person`: a review is read as who its `by` is now (a person's
token as its person), and stored so when the request is next reviewed, so one person's old token
review and new session review count once; reviews an admin's session recorded as `operator` stay
as they are and still count, and a request recorded as `operator` is kept from every admin
account's review.

A person's own token reaches only what its rules and their session's grant now both allow
(`Within`): removing them from the project stops it there at once, and roll-access revokes their
tokens confined to the project (D7).

What a person made acts later only at their rights as they are now (`maker_reaches`, asked on
every use with the action and scope the made thing exercises, nothing broader; an admin account
and the operator always pass):

- a scheduled backup runs while its maker may still `admin` and `reveal` the whole project;
- a gateway, an ACME external account binding, an audit sink, an environment's notify URL, and
  every registered provider (a rotator, SaaS rotator, outside database, directory, Kubernetes
  cluster, GitHub App, Snowflake or Atlas account, AWS role or IAM user, cloud account, CA or SSH
  CA) work while their maker is still the project's admin (`Secrets::provider_for` before issuing,
  reading, leasing, renewing or rotating through one; revoking what one issued always goes on);
- the references a person chose for another product (`bind_ref`) resolve only while they may
  still reveal what they name;
- the secrets environments a person let a roll code CI runner on someone's machine receive
  (`Secrets::register_reveal`, kept as roll code's `ci_runner_repos.secrets_by`) go to it only
  while they may still `reveal` them (`Secrets::registration_reveals`, `registration_reaches`,
  asked at every start of the runner's attempt; docs/code/ci-runners.md, "Secrets");
- a key's host binding swaps placeholders while whoever bound it may still `admin` its folder, and
  a placeholder made for a person's consumer (`maker`) while they may still `reveal` there;
- what an admin's session makes is the person's (`Caller::maker`, recorded through
  `Secrets::maker_of`, or `Caller::did` for a folder shared with another project, a one-time share,
  a secret request, a gateway, an ACME binding, a placeholder and a dynamic lease, so offboarding
  revokes an admin's leases too), and the audit log names the person (`as_operator`): it acts only while
  they're still an admin or a member who may. Rows from before that are `operator`, which always
  passes; health flags them (`operator_made`), except leases, which end at their expiry;
- what a person **registers** through a token of theirs (a sink, a notify URL, a provider) is
  theirs (`Caller::made_by` stores `usr_…`): it outlives the token, at their rights now. A row from
  before that names the token stands for its person through roll-access (`Grants::owner`). What a
  token **does** stays the token's: a folder it shared with another project, a one-time share, a
  secret request and a lease end with the token or its person, whichever comes first (`dead_exports` on every read,
  `member_changed`). Identities, gateways, backups and ACME bindings stay bound to the token that
  made them, as before members, so revoking a leaked token stops them; an admin's session's are
  the person's, as above. So are the ones that are only shown: who made a folder policy or an
  encryption key, who froze a folder, who asked for a public certificate's revocation and who had
  a CA sign a CSR. A test (`no_maker_column_is_written_from_a_callers_principal`)
  fails on a maker column bound from a caller's `principal` in the statement that writes it. It
  reads text and follows no call, so a principal handed to a function that does the write is
  read by hand (`maker-not-did.txt` lists those known);
- a link to a CA (a TLS or an SSH CA) issues only while whoever wrote it (`linked_by`) may still
  link it: each dynamic lease, and each rotation of a managed certificate, scheduled or asked (a
  refused one stays on Health, `rotation_failing`);
- a link to another product's resource (a database, a bucket, a stream, a queue, a search cluster)
  reads, issues and rotates only while whoever wrote it (`linked_by`, the person behind a token)
  may still do on the resource what it hands out ("Who links a resource"): health lists the rest
  (`link_lapsed`). A link to a registration (a rotator, an outside database…) follows the
  registration's maker instead (`provider_for`, above);
- a workload identity logs in only while its maker's session allows every action of its rule in
  each of its environments and folders, and the token it gets runs within that session too (it's
  the maker's, so `Within` caps it on each request);
- their tokens and any token one of those made act within their session (`Within`); a sync pushes
  as them (`person_caller`).

When a member is removed, leaves, is demoted or deletes their account, rolld also calls
`Secrets::member_changed`: the folders they shared with other projects stop being shared and the
project's gateway links are re-checked at once (one they opened, or of a gateway they made,
closes with 4401) once they may no longer manage the project, and the one-time shares they made end and the dynamic leases
issued to them are revoked once they're no longer a member. Their personal overrides stay (only
they read them, and they can't). When their account is disabled (an admin, SCIM), stops being an
admin's or is deleted, rolld calls `Secrets::person_offboarded`, which runs the same hook in every
project holding an open share, a live lease, a shared folder or a key bound to hosts they made
(themselves, or a token or identity of theirs) and in their memberships' projects, never one only
others made things in (`SecretsMemberRechecks` counts them). It looks only at what's theirs:
roll-access lists every grant they own, ended ones too (`Grants::try_grants_of`), and the
identities those or they made, so it reads their rows alone, never every token's in the
deployment; a lookup that fails is an error (rolld logs it), never "they made nothing". A disabled person counts as no
member anywhere (docs/accounts.md, "Offboarding"). Enabled again, they get nothing back.

So removing or demoting a member stops or narrows what they made at once. rolld asks roll-accounts
and roll-access on every use; a lookup that fails is an error, not a disabled account.

Anyone may put any resource on their own canvas, so a project reaches a resource only where the
workspace trusts it to (`Workspace::trusts`, docs/workspace.md "What a canvas stands for"): the
operator's and an admin's projects their whole canvas, a person's only repos under their own roll
code owner (`ada/…`).

- **Links, audit sinks and syncs to roll's products** (`members`) take only what the project is
  trusted for: a link reaches a resource's credentials as the operator. A person's project can link
  its own rotators. This lifts per product once each says who owns a resource.
- **roll code and roll previews** (checks, previews and sandboxes getting values, leak blockers,
  missing-key notices) count a project only for repositories it's trusted for: otherwise anyone
  could hand a stranger's previews their variables (say, a `DATABASE_URL` pointing at their own
  server), or watch a stranger's landings for their values.

### Read quotas

A token or a person reads values at most 600 times a minute, counted across every node in the
database they share (the operator sets it:
`ROLL_SECRETS_READS_PER_MINUTE`, 0 for no limit), as Vault's rate-limit quotas: past that,
`…/values`, `…/resolve` and a key's reveal answer 429 (`rate_limited`) for the rest of the minute,
before anything is decrypted, issued or audited. roll's own runtimes (apps, previews, checks,
syncs, workload identities' logins) and the operator aren't held to it. A service that reads in a
loop should cache (the clients' `cacheTtl`) or follow the digest (`watch`).

### Reach

`GET …/environments/{env}/reach?path=&key=` (`roll secrets reach [KEY]`, a key's menu "Who can
read it…" in the dashboard) answers, for a folder or one key, every way its values can leave roll:
before rotating after a leak, or for a review. It's a project admin's, since it lists the project's
credentials as the tokens list does. Names and metadata only, never a value:

- **Who could**: the tokens and workload identities whose scope covers it, each with what it may
  do there (read, reveal, write, admin; decided by the same scope check requests are), when it was
  last used and when it ends; and whether code roll hasn't vetted (checks, sandboxes, previews)
  can read it, which is so unless the environment is protected.
- **People** (`people`): the project's members whose role reveals it now (`{user, handle, role,
  actions, admin?}`), decided by their session grant as their own requests are
  (docs/members.md); an admin account reveals everything whatever its role (`admin: true`). The
  operator's admin accounts are a count (`admins`). Members v1.1's groups add the people of a
  group that holds a role here once they land.
- **Their agents** (`clients`): live OAuth connections (`rlo_…`: a person's MCP client or app)
  whose rules reach it, in the shape of `tokens`, by person (`created_by`). A person's connection
  reaches only what their role does (#644). A cut-off's `tokens` revokes these too.
- **Services** (`services`): roll apps services the project stands for (the workspace's `trusts`)
  whose environment reads it, `{service, name, environment, through, last_deployed_at}`. A
  service environment reads the project's environment of its name (its root folder), so it reads
  this folder when that's the folder itself or one importing it or based on it (`through:
  "env:/path"`), or through one of its variables' `roll://` references (`through` is the
  reference). Whenever it last deployed: what runs holds the value until it's redeployed.
- **Sandboxes** (`sandboxes`): live agents sandboxes holding a copy of its values, `{id, name,
  owner, by, from, keys}` (with `key`, only that key).
- **Who knew** (`knew`): people who read its values in the last 30 days and may no longer reveal
  them, `{user, last_at, reads, why, via, registrations}` (`why`: `left` the project, their `role`
  no longer reveals it, or their account is `gone`). They still know what they read: rotate it. A
  backup or a backup verify reads every folder: `via: "backup"`, and `registrations` names what
  their backups carried out with their keys, and what to do about each (rotate a credential,
  re-issue a CA). A scheduled backup counts for whoever set the schedule up.
- **Backups** (`backups`): the project's backup schedule, `{bucket, recipient, created_by,
  registrations, last_at, paused_at, stopped}`. Every value leaves in each backup, and only the
  holder of `recipient`'s secret key opens them; `stopped` says its maker may no longer back the
  project up, so it backs nothing up.

roll secrets knows no product: rolld answers which services and sandboxes hold a project's
secrets (`reach::Holders`, from roll apps' and roll code's stores; names and references only:
roll apps keeps each variable's `roll://` text beside its sealed value when it's set, so reach
opens no value, write-only ones included).
- **Where it goes by itself**: syncs of that folder (and that key), projects the folder is shared
  with, and this project's folders that import it.
- **Where it goes by itself** also counts folders that import it and environments based on it
  (previews), and theirs in turn, as reads follow them (up to 8 steps and 256 folders; `truncated`
  says when there were more). A read crosses into another project once, from here to the project
  it's shared with (while it's shared), and never on into a third; that project is named only as
  `project prj_…`, never its environments. Syncs of this project's importing folders are listed.
- **Who did**: everyone who revealed, exported, resolved or synced it in the last 30 days, with
  how often and when last (the audit log), here or through those folders (`operator (through
  staging:/)`); another project's readers are named by the project, not their tokens. Reads through
  a `${…}` or `roll://` reference in another key are recorded where they happened and aren't
  counted: the answer says so (`uncounted`).

Who could lists roll-access's live tokens (`rlt_…`) by what each may do here, workload identities
by their identity rather than each login, and OAuth connections (`rlo_…`) apart, as `clients`.
Reach is a project admin's: it names the project's members, which its admins see on the members
page already.

It also lists what the folder has handed out that's still out: dynamic credentials issued for
its keys and not yet revoked (`leases`), live placeholders of its keys wherever they were
resolved (`placeholders`: `{id, key, consumer, maker, through, expires_at}`), open one-time shares made from them (`shares`, as their
makers said with `from`), and how many of the project's open shares don't say where their value
came from (`unattributed_shares`). `frozen` says whether it's frozen, and by whom and why.

#### Cutting it off

`POST …/environments/{env}/reach/cut-off?path=&key=` with `{why, tokens?, identities?, leases?,
placeholders?, shares?, syncs?, freeze?}` (`roll secrets reach [KEY] --cut-off --why "…" [--freeze]`, the reach
dialog's "Cut off…") cuts everything reach lists, in one call. It's a project admin's, as reach is.
Each part is on unless it's `false`, except `freeze`, which is off unless it's `true`. It reads
reach as the caller sees it (the list the confirmation showed), then:

- **Tokens**: roll-access's grants that reach it are revoked through roll-access's own bulk revoke
  (`Access::revoke_many`, called in process through `Workloads::revoke_many`): one write per call,
  all or none, at most 500 ids a call, each grant with `revoked_why` (`cut off from
  production:/ STRIPE_KEY: <why>`) and its own audit row in roll-access's log. More than 500 go in
  several calls; `batches` says how many.
- **Who revokes which token.** A project's admin (a person who owns the project, or a token with
  `admin` there) revokes only tokens confined to the project: every rule of the grant, for every
  product, names this project (`{project}`, or secrets' `{id}`), with no `*`, no other project, and
  no `ask_otherwise`. `access::confined_to` reads the rules as data; anything it can't prove
  confined counts as reaching beyond. Those stay, listed under `skipped` (`{id, name, why}`, `why`
  "reaches beyond this project: the operator revokes it"), so the admin can ask the operator, and
  reach marks each with the same `skipped` before the confirmation. The operator (and an admin
  person) revokes every token that reaches the folder, theirs included. Without this, one
  project's admin could revoke the operator's all-projects tokens and cut off every other
  project's CI. Identities and their logins are the project's own (each login is one rule naming
  this project), so any of its admins cuts them off.
- **Identities** that reach it are disabled (`disabled_at`, `disabled_why`): a login answers 403
  until an admin enables it again (`PATCH …/identities/{id}` with `{disabled: false}`). Their live
  logins' grants go through the same bulk revoke (`logins` counts them). A login that races the
  cut-off can't keep its token: it's recorded only while the identity is still enabled.
- **Leases**: dynamic credentials issued for its keys (or the key) end, each revoked at its
  product outside the transaction, as `DELETE …/leases/{id}` does; one the product refuses goes
  back to the sweeper and is named under `failed`. A retired managed credential waiting out its
  grace isn't tied to a folder and ends on its own; rotate the key to replace the current one.
- **Placeholders** of its keys (or the key), wherever they were resolved, end in the transaction
  (`placeholders`), freeze or not: roll's proxies refuse them at the next request (see "Using a key
  without seeing it").
- **Shares**: open one-time shares made from its keys expire, and the projects the folder is
  shared with stop reading it: its exports are removed (`projects`), so their importing folders
  lose its values at once. An export is the whole folder's, so a cut-off of one key removes the
  folder's exports too; share it again once the key is rotated. Shares that don't say where they
  came from are left alone (revoke them by hand if they might hold it).
- **Syncs** that push it (its own, and this project's importing folders') are paused
  (`paused_at`, `paused_why`): nothing is pushed, and running one answers 409 `paused`, until an
  admin resumes it (`PATCH …/syncs/{id}` with `{paused: false}`). What changed meanwhile goes out
  on the next pass.
- **Backups**: the project's backup schedule is paused (`backups`): every value leaves in each
  backup. Backups already taken can't be called back: `rotate` lists, for each person in `knew`
  who took one, what it carried out and what to do about it. Setting the schedule up again
  (`PUT …/backup/schedule`) resumes it.
- **Freeze** (off by default): reads of the folder's values answer 423 `frozen`, the shape of
  `kms_denied`, to everyone but its admins, also through a folder that imports it, an environment
  based on it, a reference, or the history. Admins still read and write, so they can rotate.
  An admin here is who the caller is, not only what it may do: the operator, a signed-in person,
  or a roll-access token with `admin` there. roll's own readers never pass a freeze, though they
  may do everything in-process: apps' services, roll code's checks, sandboxes and previews (an
  untrusted caller), other products' `roll://` references, workload identities' logins, share
  links and syncs (a sync made after the freeze pushes nothing: its pushes fail with `frozen`
  until the freeze is lifted). Names and metadata stay readable. `DELETE …/reach/cut-off?path=` lifts it: a standing
  admin's (D16), since lifting an incident's freeze lets every reader back in, and an elevated
  admin may be whom the incident is about (cutting off stays open to an elevation: it only takes
  access away). A freeze is the folder's, not the folders under it, as reach is.

What's roll secrets' own (identities, shares, exports, syncs, the freeze) changes in one
transaction; revocations happen outside it. One audit row (`reach.cut_off`) names what was cut and
why, beside the rows the revocations write themselves. The answer lists what was cut (`tokens`,
`identities`, `logins`, `leases`, `shares`, `projects`, `syncs`, `backups`, `frozen`), what to
rotate that left in backups (`rotate`), what was left to the
operator (`skipped`), and what couldn't be, each with why (`failed`), without stopping the rest. It's idempotent: a second call cuts what's
left (a bulk revoke that failed, a lease its product refused).

#### During an incident

A value leaked (a log, a laptop, a fork), or a credential that reads it did:

1. **Look.** `roll secrets reach KEY` (or the key's "Who can read it…"): who could read it, where
   it goes by itself, who did in the last 30 days.
2. **Cut off.** `roll secrets reach KEY --cut-off --why "INC-123: STRIPE_KEY in a CI log"`. Add
   `--freeze` when nobody but the admins should read the folder until it's rotated (services that
   read it start failing with 423, loudly). A project's admin revokes the project's own tokens; a
   token that reaches other projects too is left and listed as `left` (`skipped`): hand those
   names to the operator, who runs the same cut-off and revokes them.
3. **Rotate.** A managed key: `roll secrets rotate KEY` (or the dashboard's Rotations). A plain
   value: issue a new one at its vendor and set it. Admins can do both while it's frozen.
4. **Restore.** `roll secrets reach --unfreeze`, resume the syncs (`PATCH …/syncs/{id}`), enable
   the identities that should log in again, share the folder again, and make new tokens for what
   needs them. The audit log has every step.

Measured (release, 2026-11-14, `examples/bench.rs`, load average about 52): at its cap, 300 folders
importing production (it follows 256), each read once, reach takes 5–7 ms on SQLite and 120–150 ms
on Postgres. The audit is read once per project and filtered in memory (it was a query per folder:
55–89 ms and 254–302 ms); what's left on Postgres is the walk's two queries per folder.

### Decoys

A decoy key (a honeytoken, as GitGuardian's are) is a credential made to be found. It's stored
where an intruder would look, and any use of it raises an alert. `POST …/environments/{env}/decoys
{key, kind, path?, resource?}` (`roll secrets decoy add KEY --kind rlt [--path /ci]`, `--kind
postgres --resource <database>`, the folder's menu "Add a decoy…") makes a new key whose value is
a decoy credential:

- **`rlt`**: a roll token that roll-access made as a decoy (docs/permissions.md, "Decoy tokens").
  It allows nothing, whatever its rules say. Any use is refused as an unknown token is, so whoever
  holds it learns nothing. roll-access records the use on the token, writes its own audit row,
  mails the decoy's owner (whoever planted it; from an admin's session, the person behind it, never
  the operator) and the admins, and tells roll secrets (`Access::on_decoy`). roll secrets keeps no
  token store: rolld mints the decoy through `Workloads::mint_decoy`.
- **`postgres`**: a connection string for a role of `resource`, a roll Postgres database the
  project may link (on its canvas, as a link's). It's the root branch's connection string with a
  role and password shaped like the ones links issue (`roll_` and 12 letters and digits, 32
  characters), made by the function that makes an issued role's URL (from the branch's own
  role's connection string where it has one), so the host, port, database and options are a
  link's. The role can
  never log in, and roll keeps no password for it: the password exists only as the key's value.
  - rolld's postgres `LinkProvider` asks roll Postgres for the role through a typed route,
    `POST /v1/projects/{id}/decoy-roles {role}` (`DELETE …/decoy-roles/{role}` drops it). roll
    Postgres makes it `NOLOGIN`, with no password, on the root branch (refused if the name exists),
    and keeps it in `decoy_roles (project_id, role)` with a random SCRAM salt of its own.
  - Its proxy checks every login's role against that table after the endpoint resolves and
    before it wakes a compute: one statement over three primary keys (7 µs in a debug build under
    load, against 88 ms for the whole login). A decoy's login is answered by the proxy itself, on every endpoint of the database
    (branches and replicas too), and never wakes a compute.
  - The answer is Postgres' own, byte for byte: the SCRAM exchange as Postgres runs it for a
    role that doesn't exist (the role's own stable salt, a 24-character server nonce, 4096
    iterations), then `FATAL 28P01 password authentication failed for user "…"`. Every malformed
    message a prober can send gets the error Postgres would give (`pg-proxy/src/decoy/` ports
    `CheckSASLAuth`, `scram_exchange` and its parsers, and `NegotiateProtocolVersion`). It
    answers as late as the compute would: as long as the endpoint's last start when it's
    suspended, plus the time a running compute takes to answer.
  - What moves between Postgres minors (each error's source file, line and routine, the newest
    protocol, the refusal's words) isn't written in roll: it's learned from the compute image
    itself (`pg_proxy::decoy::learn`). The first time a compute of an image starts on a node,
    roll Postgres sends it every probe the decoy answers, as a role that doesn't exist, and keeps
    the answers (`compute_answers` in its catalog, by image reference) only if the decoy, answering
    from them, says exactly the same to every probe. Decoy roles are made only on an image whose
    answers are known. Each configured image is learned at start, in the background, from a
    throwaway compute (claimed in `compute_answer_claims`, so one holder at a time, and retried
    with a backoff), so no decoy's login waits for it: a slow first refusal would tell a decoy
    apart. A login on an image still not learned (one first seen at a login) waits for it: from
    the endpoint's compute when it's up, else from a throwaway compute of the image (never the
    endpoint's, so a decoy's login still wakes nothing). On an image the decoy can't match (an operator's own
    `image`), decoy logins go to Postgres like any other, which refuses the `NOLOGIN` role as a
    missing one (and wakes a suspended endpoint), still alerted.
  - The compute images are pinned (`pg_control::config::IMAGES`, `tag@sha256:` of the
    multi-arch index): a new minor is a deliberate change that `pnpm test:pg` checks. A tag that
    moves under a suspended endpoint is only noticed at its next start, so keep an operator's
    `image` pinned too.
    `pg-control/tests/e2e.rs` compares each path with a compute's answers to a missing role.
  - Each login is told to rolld (`Control::on_decoy_login`: the endpoint, the client's address
    from the PROXY header, the time), which hands it to `Secrets::decoy_used` as `on_decoy` does
    for tokens. The alert names the endpoint, never the role.
  - Someone who can read the database's catalog (its owner) can see the role is `NOLOGIN`; the
    decoy is for whoever can't.
- `aws` isn't here: an AWS decoy needs an AWS account and CloudTrail.

The key is an ordinary change (as a `PUT` of the key makes), so it reads, resolves, exports and
syncs like any other key. Only the project's admins (`admin` over the whole project) see that it's
a decoy, and only in a signed-in session (the dashboard) or with the operator token:
- the `decoy` on `Secret` in the folder's list and on the key: who planted it and when
  (`created_by`, `created_at`), and its uses (the dashboard's "decoy" badge, which says who planted
  it, and "used N×" in red once it's been used);
- `decoy_used` in health, with the same `decoy` on the finding (and decoys left out of `stale` and
  `unread` there);
- its `secrets.alert.decoy_used` rows in the audit log, one per alert, in listings, exports and the
  audit sinks such a caller made;
- its `decoy_used` notices, at a notify URL such a caller set.

Planting writes no audit row of its own: the change's only row is the key's ordinary
`secrets.write`, as any new key's is, and the `decoy` on `Secret` is the record of who planted it.
(Plants from before this wrote a `secrets.decoy` row; it's treated as an alert row is.)

Every token gets the same answers as for any key, an admin's too: `rlt_` and `rlo_` grants (so an
agent on roll MCP), workload identities' logins and roll's own in-process consumers. A
prompt-injected agent, or whoever holds a leaked admin token, can't tell the decoys and skip them,
which is who a decoy is for. `Caller::sees_decoys` is the one check. Their audit listings and
exports leave the alert rows out, and sinks a token made never get them. The hash chain covers
every field of a row, so redacting a row would fail `audit verify` as surely as leaving it out; an
export without those rows has a gap at each, as any filtered export does (verify the log with `GET
…/audit/verify`, or offline with the operator token's export; a session's has the decoys' rows,
and a gap only where another person wrote a personal value). Such a gap only says some
decoy was used at some time, never which key: with no plant row, nothing in a token's view sits
next to a decoy's own write. Nothing marks a decoy in the grid, reach or a sync's target: syncing a
decoy into CI, or exporting it into an old config, is the point.

A notify URL remembers whether a session or the operator set it (`notify_set_by_session`, set by
`PUT …/policy`; a URL from before is counted as theirs only when every policy change the audit log
still holds for its environment was). A URL a token set gets every other notice but never a decoy's:
neither the alert nor `decoy_used` in the daily notice, and a decoy notice queued before a token
replaced the URL is dropped. The audit row and the Health finding still record the use. The daily
notice lists a decoy as `stale` as it would any key, whoever set the URL, so a channel can't tell
the decoys by which old keys are missing.

Planting one (`POST …/decoys`) takes a session or the operator token too: a token that planted one
could tell it from the rest. In a protected environment it lands without a change request. It
changes no value anyone has, and only an admin (who could lift the protection) may plant one.
Ordinary writes still end a decoy by rights alone (deleting the key or giving it a value), and say
nothing about it.

**What to plant where.** Put it somewhere only an intruder reads, under a name a real credential
would have (`LEGACY_DEPLOY_TOKEN`, `ROLL_ADMIN_TOKEN`). For example:
- a CI system's variables, synced from a folder;
- an old branch's `.env`, or a backup's config;
- a wiki page about deploys;
- a developer laptop's shell profile.

One decoy per place tells you which place leaked.

A leak scan that finds an `rlt` decoy leaves it armed: being found is what it's for, and it allows
nothing. That's roll code's landings, GitHub's secret scanning, a report (`leaked: true`), break
glass and pushes to GitHub (roll-access's `revoke_leaked` skips a decoy and writes an audit row,
`decision: decoy`, saying where it was seen). roll secrets still answers its value as any key's
there (a token can't tell a decoy by what a scan says), so a roll code change that adds it is
blocked by `secret_leak` like any stored value, and health's `leaked` leaves a live decoy out for
whoever sees decoys (nobody should rotate one). Plant it in a roll code repo only with an admin's
`bypass`; anywhere roll doesn't scan, it needs nothing.

**When it's used.** roll secrets counts every use and raises `decoy_used` at most once an hour per
decoy:
- an audit row (`secrets.alert.decoy_used`, by `roll:decoys`, with the source address), which the
  environment's Activity shows under Alerts and audit sinks carry to a SIEM;
- a notice to the environment's notify URL, if a session or the operator set it (the same outbox
  and retries as read alerts);
- `decoy_used` first in health, until the decoy ends.

Each names the key, the environment, the folder, when and the address it came from, and what it
called: the route pattern for an `rlt` (never the path or query), the endpoint for a `postgres`.
It never names a value. The last use's where stays on the decoy for those who see decoys (an
admin's session, the operator): `used_at`, `used_ip`, and `used_route` (`rlt`) or `used_endpoint`
(`postgres`), next to `uses`. The badge's tooltip and the health finding say it ("used 3×, last
from 203.0.113.7 on ep-abc123, 2m ago").

**What to do.** Someone has read the place the decoy was planted:
1. Cut off whatever can reach that place (the CI system's tokens, the repository's deploy keys, the
   laptop's sessions).
2. Rotate the real credentials stored beside the decoy (`roll secrets rotations --rotate-due`, the
   Health view).
3. Delete the decoy key and plant a new one.

**Ending.** Changing a decoy key's value, linking it, or deleting it (its folder, its environment or
its project too) ends the decoy. The write marks it ended in its own transaction, and its token is
revoked (or its role dropped from the database and from the proxy's table) right after, outside the
transaction (roll-access and roll Postgres are other stores). The sweeper retries what fails. A copy promoted or rolled back into another key holds a token that stops working
once the decoy ends. An `rlt` decoy whose token was revoked in roll access (its tokens page) ends
too, at the sweeper's next pass (`Workloads::decoys_revoked`): its badge goes, and a
`secrets.alert.decoy_ended` row (only for those who see decoys) says why, so nobody counts on a
trap that's gone.

### Workload identities (OIDC)

A CI job or a cluster logs in with its own short-lived OpenID Connect token instead of holding a
long-lived token, as Infisical's OIDC auth, Doppler's identities and Vault's JWT auth do: nothing
long-lived sits in a CI system's settings, and a leaked log or fork can't reuse a login past its
minutes.

- **An identity** (`…/identities`, admin) names an `issuer` (the token's `iss`), an `audience`
  (`aud`, default this server's URL from the CLI and the dashboard, so a token minted for one roll
  server isn't good at another), a `subject` (`sub`, or a pattern of it where `*` stands for
  any run of characters), up to ten other `claims` that must match (`ref`, `environment`,
  `repository_owner_id`…; see "Claims" below), and the scope of what a login gets: environments, folders and actions
  like a token's (never more than its creator has) for `ttl_minutes`, 5–60 (default 15).
- **Shared issuers.** GitHub Actions, GitLab.com, Terraform Cloud, Buildkite and Google sign for
  every tenant they host, so an identity of theirs must name one tenant literally in its subject
  (`repo:acme/web:…`, `project_path:group/project:…`, `organization:acme:…`, a Google service
  account's numeric id exactly): `repo:*` would let anyone's job in. Azure's issuers are one per
  organization (`https://vstoken.dev.azure.com/<organization id>`) or Entra tenant
  (`https://login.microsoftonline.com/<tenant>/v2.0`), but every project, pipeline and app in it
  shares them, so an identity names one pipeline (`p://acme/shop/deploy`) or service connection
  (`sc://acme/shop/roll-prod`, or Entra's `/eid1/…` subject) exactly, without `*` (see "Azure
  Pipelines" above). CircleCI's issuer is one per organization
  (`https://oidc.circleci.com/org/<organization id>`) and Bitbucket Pipelines' one per workspace
  (`https://api.bitbucket.org/2.0/workspaces/<workspace>/pipelines-config/identity/oidc`), shared
  by every project or repository in it, so a CircleCI identity names one project
  (`org/<org id>/project/<project id>/…`, or v3's `org:<org id>:project:<project id>:…`) and a
  Bitbucket one starts with one repository's UUID (`{<repository uuid>}:*`). A GitHub identity
  already names one repository, but by name: Health warns about one whose subject and claims don't
  pin `repository_owner_id` or `repository_id` too (`identity_by_name`), since a name is
  registered again by someone else once its owner is renamed or deleted, and the numbers never
  are. It's a warning; its logins still work. An issuer is that issuer however a token spells it (a trailing slash,
  Google's scheme-less `accounts.google.com`). The rule, and the claims' rules below, are checked
  when an identity is made, restored or enabled, and again at every login before its token is
  verified: one saved before a rule (or before it knew a spelling) is refused with a 403 naming
  only the identity, and Health lists it while it's enabled (`identity_refused`, its id and the
  rule's reason) until an admin makes it again with a subject that names one tenant. Narrow further with claims
  (`ref=refs/heads/main`, or GitHub's `environment`). A token that lives longer than a day is
  refused. Key fetches are one at a time per issuer, and a failed one isn't retried for 30 s.
  Logins are capped at 120 a minute per identity and 240 per client address (429 `rate_limited`),
  counted per node before any work.
- **Claims.** Each of an identity's `claims` maps a claim to a value or a pattern with `*` (the
  subject's rules: `*` is any run of characters, nothing else is special, never `**` recursion).
  The key is a top-level claim's name (`ref`), or a JSON pointer (RFC 6901, starting with `/`)
  into nested claims: `{"/realm_access/roles": "deployer"}` for Keycloak's realm roles,
  `{"/groups": "team-*"}` for Entra ID's `groups` or `roles`, `{"/groups_direct": "acme/ops"}` for
  GitLab's. In a pointer `~1` stands for `/` and `~0` for `~`, and a decimal segment indexes an
  array (`/groups/0`). Through a pointer, an array claim matches when any of its first 256
  elements does (one level: an array inside an array never matches), and numbers and booleans
  match their JSON text (`2`, `true`). A plain name matches only a string claim, as rules made
  before pointers did, so an existing rule never starts matching a list or a number it used to
  refuse: write `/groups`, not `groups`, to match a list. An object, `null` or a missing claim
  never matches. A pointer has at most 8 segments,
  none empty, and can't start at `iss`, `aud`, `sub`, `exp`, `nbf` or `iat`. Claims only narrow
  the subject: a shared issuer's subject still names one tenant, whatever the claims say. The rules
  are `roll_oidc::check_identity` when an identity is made and `roll_oidc::admits` at each login,
  which roll-access's trusted machine clients and roll apps' and roll previews' OIDC rules use too.
- **Runs from a pull request, in the base repository.** GitHub's `pull_request_target` and
  `workflow_run` run the base repository's workflow, with its permissions and the base branch's
  `sub` (`repo:acme/site:ref:refs/heads/main`), on something anyone can start: a fork's pull
  request, or that pull request's workflow finishing. A workflow there that checks out the pull
  request's code (a "pwn request") hands that code a token roll would otherwise take for `main`.
  So an identity takes a GitHub token from either event only when its `claims` name `event_name`:
  `{"event_name": "pull_request_target"}` for that event, `"*"` for every event. Otherwise the login
  is a 403 naming the event and `event_name`. Every gate that takes workload tokens applies the same
  rule (`roll_oidc::admits`): roll-access's trusted machine clients, roll apps' and roll previews'
  OIDC rules.
- **Which run logged in.** The `identity.login` audit row keeps the token's `sub` and a few claims
  that say which run it was, each at most 128 characters: GitHub's `event_name`, `run_id`, `sha`,
  `workflow_ref` and `actor`, GitLab's `pipeline_id` and `user_login`, a Kubernetes pod's name and
  uid (`roll_oidc::run_claims`; never other claims, never the token). roll-access's machine-client
  sign-ins keep the same under `run`.
- **Pinned keys, for an issuer roll can't reach.** A cluster signs its service accounts' tokens as
  `https://kubernetes.default.svc.cluster.local` (k3s, kind, kubeadm, a private EKS endpoint), an
  issuer roll can't and shouldn't fetch. An identity can carry the issuer's public keys instead
  (`jwks`, a JWKS document up to 64 KiB with at least one RS256 or ES256 key; as Vault's
  `jwt_validation_pubkeys`): the issuer is then only compared with the token's `iss`, never
  fetched, and only those keys verify a login (`pinned_keys` counts them). When the cluster's keys
  change, replace them (`PUT …/identities/{id}/jwks`, `roll secrets identities keys ID --jwks
  FILE`): the id, and every pod's `ROLL_IDENTITY`, stays. During a rotation, give the old and the
  new keys in one JWKS. Replacing them is making the identity: it then acts only while whoever
  replaced them can sign in and reach the project, and the tokens its logins got so far are revoked
  (workloads log in again; with #56, `roll run --watch` does it by itself on the 401).

  ```sh
  kubectl get --raw /openid/v1/jwks > jwks.json
  roll secrets identities add pods --jwks jwks.json --audience roll --for-env production \
    --issuer "$(kubectl get --raw /.well-known/openid-configuration | jq -r .issuer)" \
    --subject system:serviceaccount:shop:web
  ```

  Checked on k3s 1.33: a pod running as `shop/web` with a projected token for audience `roll`
  (`ROLL_OIDC_TOKEN_FILE`) ran `roll run` with production's values, and the audit log names
  `system:serviceaccount:shop:web`.
- **roll's own issuer.** An identity for roll's own issuer (`<public URL>/v1/secrets/oidc`) takes
  roll apps' instance tokens: its subject is one `roll-apps:<this project>:<service>:<env>`, no
  pattern and no other project's, and its tokens are checked against roll's keys in process
  ("roll's tokens for other products", above).
- **Who makes them.** Identities are made by people (or the operator), never by a token or a
  login; a login can't create tokens either, so nothing it makes outlives it.
- **Login.** `POST /v1/secrets/login {identity, token}` (public: the token is the credential)
  checks the signature against the issuer's keys (RS256 or ES256; its discovery document's
  `jwks_uri`, fetched over the guarded client: HTTPS, public addresses, no redirects, bounded reads;
  cached an hour, fetched again early for a new key id, kept a day if the issuer is down), `iss`,
  `aud`, `exp` and `nbf` (60 s leeway), the subject and the claims; then roll-access mints a
  `workload` token (`Access::mint_workload`: the identity's scope and client addresses for its
  TTL, owned by whoever made the identity, refused once they can't sign in; 409 past 1,000 live
  per owner). The token is looked up on every request like any other; secrets remembers which
  login got it (`identity_logins`), so its requests are `identity:<id>` in the audit log, and the
  login itself is `identity.login` with the token's `sub` and its id. Deleting the identity
  revokes every token it gave out.
  An OIDC token can be exchanged more than once while it lives (as with Vault): each login is
  audited.
- **The CLI.** With `ROLL_IDENTITY=idn_…` and no `ROLL_TOKEN`, `roll secrets …` and `roll run` log
  in by themselves, with the token from `ROLL_OIDC_TOKEN`, `ROLL_OIDC_TOKEN_FILE` (a Kubernetes
  projected service account token), Azure Pipelines' own endpoint (`SYSTEM_ACCESSTOKEN` mapped
  into the step: "Azure Pipelines" above), GitHub Actions' own endpoint (`permissions: id-token: write`;
  audience `ROLL_OIDC_AUDIENCE`, default the server's URL), or a VM's metadata server
  (`ROLL_IDENTITY_KIND=gcp` or `azure`, the same audience; "On a VM"):

  ```sh
  roll secrets identities add deploy --github acme/web --claim ref=refs/heads/main --for-env production
  ```

  ```yaml
  permissions: { id-token: write, contents: read }
  env: { ROLL_API_URL: https://roll.example.com, ROLL_IDENTITY: idn_… }
  steps:
    - run: roll run --env production -- ./deploy.sh
  ```

  A login lasts its TTL (5 to 60 minutes). A long-running process (`roll run --watch` in a pod,
  `render --watch`) logs in again by itself a quarter of the way before its login ends (at least
  30 s before), reading `ROLL_OIDC_TOKEN_FILE` again, since Kubernetes rotates a projected token's
  file. That login runs in the background while requests go on with the current token; one that
  fails or takes over 30 s leaves the current token in use while it lasts (tried again every 15 s;
  its lifetime is measured on the process's own clock). A token that has ended, or that the server
  refuses (401), logs in again before the next request: a pod needs no stored secret, as with Vault's Kubernetes auth. The cluster's service
  account issuer has to be one roll can fetch keys from (EKS's and GKE's are public URLs):

  ```yaml
  # the pod: a projected token for roll's audience, and the identity to log in as
  env:
    - { name: ROLL_API_URL, value: https://roll.example.com }
    - { name: ROLL_IDENTITY, value: idn_… }
    - { name: ROLL_OIDC_TOKEN_FILE, value: /var/run/secrets/roll/token }
  volumeMounts: [{ name: roll-token, mountPath: /var/run/secrets/roll }]
  # volumes: [{ name: roll-token, projected: { sources: [{ serviceAccountToken: { audience: roll, path: token, expirationSeconds: 3600 } }] } }]
  ```
- **A CI job, end to end** (no stored secret: the job logs in as an identity limited to staging,
  then checks the environment and the repository before it tests): [GitHub
  Actions](secrets/platforms.md#github-actions).

### AWS IAM

A machine on AWS logs in with its own IAM role, as Vault's AWS auth (its IAM method) and
Infisical's AWS Auth do: an EC2 instance profile, an ECS task role, EKS's IRSA or Pod Identity, a
Lambda's role, or an IAM user's keys. Nothing is turned on in the account (unlike
`GetWebIdentityToken`, which needs IAM outbound federation), nothing is stored on the machine, and
roll holds no AWS credential.

- **How.** The client signs an `sts:GetCallerIdentity` request with the machine's credentials
  (Signature Version 4) but doesn't send it. It sends the signed request to roll
  (`POST /v1/secrets/login {identity, aws: {method, url, headers, body}}`), roll sends it to STS,
  and STS answers who signed it. roll then mints the same `workload` token an OIDC login gets
  (the identity's scope and addresses, its TTL, `identity.login` in the audit log with the ARN).
- **An identity** (`POST …/identities {name, kind: "aws", arn, environments?, paths?, actions,
  ttl_minutes?, allowed_ips?}`, `roll secrets identities add web --aws ARN`, or "AWS" in the
  dashboard's New identity) takes one role or user in one account:
  - `arn:aws:iam::123456789012:role/web`: any session of the role. That covers an instance
    profile's, a task's or a pod's. A role's path may be given; it isn't compared, since role
    names are unique in an account and a session's ARN drops the path.
  - `arn:aws:sts::123456789012:assumed-role/web/i-*`: only sessions whose name starts with
    `i-` (EC2 instances), or one session exactly without the `*`. A session name isn't a security
    boundary: whoever may call `sts:AssumeRole` on the role picks the session name, so anything
    that can assume `web` can name its session `i-…`. Only the role is the boundary; use a
    session prefix to tell your own workloads apart, never to keep someone out.
  - `arn:aws:iam::123456789012:user/ci`: one IAM user.

  A `*` anywhere but the end of a session name is refused, as is the account's root and a
  federated user. The ARN already names its account, so there's no separate `bound_account`.
- **What roll checks before it sends anything.** A client can't choose where roll sends the
  request:
  - The method is `POST`. The URL is exactly `https://sts.amazonaws.com/`,
    `https://sts.<region>.amazonaws.com/`, `https://sts-fips.<region>.amazonaws.com/` or
    `https://sts.cn-<…>.amazonaws.com.cn/`, with no path, query, port or user. roll rebuilds the
    URL from that host and checks it again before it sends.
  - The body is exactly `Action=GetCallerIdentity&Version=2011-06-15`.
  - The signature covers `Host`, `X-Amz-Date` and `X-Roll-Server-ID`, and nothing roll doesn't
    send. Only `Authorization`, `Content-Type`, `X-Amz-Date`, `X-Amz-Security-Token`,
    `X-Amz-Content-SHA256` and `X-Roll-Server-ID` go on to STS.
  - `X-Roll-Server-ID` names this server, as Vault's `iam_server_id_header_value` does. A request
    signed for another roll or a Vault can't be replayed here, so the ID has to be unique to the
    deployment. It's `ROLL_SECRETS_AWS_SERVER_ID` on rolld, or else its configured public URL
    (`ROLL_CODE_PUBLIC_URL`), or else 32 hex characters derived from the deployment key
    (`ROLL_SECRET_KEY`, HKDF under its own label; it reveals nothing of the key). Never a URL made
    up from the host and port: two deployments can share one. Clients send `ROLL_AWS_SERVER_ID`,
    or else their `ROLL_API_URL`, so **when the ID is derived, clients must set
    `ROLL_AWS_SERVER_ID`** to it (rotating the deployment key changes it; set
    `ROLL_SECRETS_AWS_SERVER_ID` to keep one across rotations). A wrong one is refused with the ID
    to use, and the identity shows it as `server_id` (the dashboard's and `roll secrets identities
    add`'s instructions include it when it isn't the API's URL).
  - `X-Amz-Date` is within 5 minutes of roll's clock.
  - `Authorization` is `AWS4-HMAC-SHA256` with exactly `Credential`, `SignedHeaders` and
    `Signature`, each once (a component named twice, in any case, is refused), and `Signature` is
    64 lowercase hex characters. The whole header goes to STS, so the signature roll keys a login on
    is the one STS checks: each signed request logs in once, and a replay with another `Signature=`
    in front of the real one is refused, not counted as new.

  roll then sends the request through rolld's guarded client: no redirects, a 15 s timeout, and
  at most 64 KiB of the answer read. STS's refusal (a bad signature, an expired session) is a 401
  with STS's error code. An assumed role's session ARN
  (`arn:aws:sts::123456789012:assumed-role/web/i-0abc…`) matches its role.
- **A signed request logs in once.** roll keeps a SHA-256 of each accepted request's signature
  (`aws_logins`, in the database every node shares, inserted with `ON CONFLICT DO NOTHING`) and
  refuses the same signature again with a 401, on any node. Rows go after 10 minutes, once the
  request's date is out of the ±5-minute window. A signed request is still a credential until it's
  used (STS takes it for 15 minutes, roll for 5). Clients send it to roll over HTTPS only. Logins share OIDC's rate limits
  (120 a minute per identity, 240 per client address).
- **The clients.** With `ROLL_IDENTITY=idn_…`, `roll run`, `roll secrets …`, the Go client
  (`FromEnv`, `LoginAWS`) and the Python client (`from_env`, `login_aws`) sign and log in by
  themselves when there's no OIDC token (`ROLL_OIDC_TOKEN`, `ROLL_OIDC_TOKEN_FILE`, GitHub
  Actions'). `ROLL_IDENTITY_KIND=aws` picks AWS anyway, for a GitHub Actions job with an AWS
  identity. Credentials come from the AWS SDKs' chain:
  1. `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN`.
  2. The `AWS_PROFILE` profile's static keys in `~/.aws/credentials` or `~/.aws/config`. For SSO,
     run `eval "$(aws configure export-credentials --format env)"` first.
  3. IRSA's `AWS_WEB_IDENTITY_TOKEN_FILE` and `AWS_ROLE_ARN`, exchanged with
     `AssumeRoleWithWebIdentity`.
  4. The container endpoint: ECS's `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`, or EKS Pod
     Identity's `AWS_CONTAINER_CREDENTIALS_FULL_URI` with its token file.
  5. IMDSv2 (unless `AWS_EC2_METADATA_DISABLED=true`).

  The region (`AWS_REGION`, `AWS_DEFAULT_REGION`, the profile's `region`) picks STS's regional
  endpoint; without one, the client uses the global endpoint. Each login reads the credentials
  again, so rotated instance or task credentials just work. The TypeScript client has no
  workload login, OIDC or AWS.

  ```sh
  roll secrets identities add web --aws arn:aws:iam::123456789012:role/web --for-env production
  ```

  ```sh
  # on the instance, task or pod: no secret to store
  ROLL_API_URL=https://roll.example.com ROLL_IDENTITY=idn_… roll run --env production -- ./server
  ```

- **Not yet checked against real AWS.** The signing matches AWS's published Signature Version 4
  example in all three clients, and roll's checks and STS's recorded answers are tested. A login
  through real STS from an instance, a task or a pod is still to be confirmed.

### Protected environments and approvals

An environment can be **protected** with a policy: `{"approvals": 1, "approvers": [principal…],
"notify_url"?}`. With `notify_url` (a Slack or Discord incoming webhook, or any HTTPS URL; kept
sealed, the environment shows only its host as `notify`), each request opened on it is announced:
the notice is written in the request's own transaction and delivered by the sweeper with retries,
as `{text, content, project, environment, request: {id, by, message, keys}, link}` (key names,
never values; Slack markup in `text` is escaped and Discord mentions are off, since the message is
the requester's). Notices aren't signed: an incoming webhook's URL is its own credential, and the
notice carries nothing a receiver should act on without opening the request in roll.
**A new project's `production` starts protected with `approvals: 0`** (or at roll secrets'
policy's `production_approvals`, "Guardrails"). Protected means developers'
default, checks, sandboxes and untrusted previews never reach it, and deleting it takes
`?confirm=production` (with `approvals` ≥ 1 the delete is a change request too). With
`approvals: 0`, whoever may write there (an owner, an admin, a
developer who names it, a token) still writes directly, so a project with one owner never waits on
a request for its own changes; `PUT …/policy {"protected": true, "approvals": 1}` turns on the
two-person rule. `approvals` is 0–10; `{"protected": true}` without it means 1. Before #688 a
protected environment with `approvals: 0` still took change requests (0 counted as 1), so an
upgraded server's store migrates each such environment to `approvals: 1` once, when it opens and
before it serves anything (`secrets-protected-approvals-zero-kept`; one `environment.policy` row
per environment in its project's audit log, "approvals 0 → 1: kept requests as before (#688)",
or a logged warning on a sealed start): nothing loosens without someone deciding it. A project made
before this keeps whatever it had (nothing changes it silently): Health flags an unprotected
`production` (`production_unprotected`, naming what reaches it), and the dashboard's "Protect
production" there sets `{"protected": true, "approvals": 0}`. Whether or not it's protected, no
`unprotected` rule (a developer's default, a CI token's) reaches an environment named `production`
(docs/members.md, D3).

A write to a protected environment that asks for approvals (`approvals` 1 or more) doesn't apply.
It answers 409 `approval_required`, and the client opens a **change request** with the same
operations (`POST …/requests`; one can be opened where `approvals` is 0 too, and needs one
approval). A request:

- holds its operations with values encrypted, and shows a diff without values; an approver who may
  reveal them sees each value now beside the one proposed (`…/requests/{id}/values`, audited). A
  move's item names its source (`moved_from`) and the key's version there (`from_version`), and
  shows the value that moves as `proposed` to a reviewer who may reveal the key where it is now
  (audited with the rest); without that, the key and its versions only;
- needs `approvals` approvals from approvers other than its author (an empty approver list means any
  principal with `admin`). An approver named by role, `role:admin`, is anyone with that role **or a
  higher one** (an owner is above an admin, so `role:admin` counts owners; `role:owner` is owners
  alone); one named by group, `group:<id>`, is anyone in that group now. An approver list (the
  environment's `approvers`, a folder policy's) is checked when it's written: each is a member of
  the project who may review there now (an admin of it on their standing role, `usr_…`), a group
  that exists, a role (`role:admin`, `role:owner`…), `operator`, or a `token:`/`identity:` id; 400
  for anything else, so a typo or someone outside the project is never named. A list must also
  name someone who could approve now (a group with an admin of the project in it, a role someone
  here has with admin there): one that names nobody is a 400 too, since its gate could never be
  met and only a bypass would move a request; an empty list is by design (any admin). A restore keeps an
  archive's lists as they were (one who isn't a member here never approves, and is never mailed);
- **mails each person who may approve it** when it opens (every kind: a change, an environment's
  delete, a leak's rotation), and again when it's reopened after a reject: the project's members
  named, in a named group, with a named role or higher, or (no approvers named) the project's admins
  and owners; never its author, at most 20, once per request and person each time,
  queued in the request's own transaction and sent by the notifications worker through the
  person's own account address (as an elevation mails its approvers). As each mail goes it's asked
  again who the person is now, on their standing role: one who left the project, or can't read the
  request's folder or any key it changes, is mailed nothing, and the mail names only the keys in
  folders they may read. The mail names the keys, the
  environment, the folder and the request's message, with a link to it, never a value (a delete
  names the environment; a rotation, the key that leaked). No
  preference turns it off (none exists); tokens and identities aren't mailed. A request shows
  `may_review` to a caller who may review it now, as `…/review` decides (not its author, an
  approver of one of its gates who is an admin of its scope on their standing role: never on an
  elevation), and the dashboard offers Approve and Reject only on it; `waiting_on_you` to such a
  caller while a gate they may approve still needs approvals and they haven't approved it (the
  dashboard's list marks it "waiting on you"). Its `approvals` counts the people whose approval
  counts for one of its gates now (within that gate's `approval_ttl_days`, among its approvers);
  each gate's own count is in `gates`;
- shows a reader only the items in folders they may read (a move's source folder too), since an
  item's folder needn't be the request's; one that changes keys and none they may read isn't
  listed, and is 404 to them;
- **an approval counts for `approval_ttl_days`** (the environment's protection's, or a folder
  policy's: 1–30, 7 by default): an older one stops counting, in the request's view and when it's
  applied (409 `approval_required` then: ask again). Each gate shows its `approval_ttl_days`, and
  the request page marks an approval past it as expired;
- **a reject is a review like any other**: the request is `rejected` while any current review
  rejects it, but a reviewer may still change theirs (an approve replaces their reject, and the
  request follows), and its author may ask again with `POST …/requests/{id}/reopen` (`roll secrets
  requests reopen ID`): **every review is dropped, approvals as well as rejects**, the request is
  `open`, and its approvers are mailed again, so each decides anew (a reject is a veto its author
  can't step around by reopening; requests are immutable, so the answer to it is in the reviewers'
  hands). Reopening someone else's request is a standing admin's from their signed-in session or
  the operator's token (403 for an elevation, 403 `needs_session` for a token or a call through
  roll's MCP server): it discards others' reviews. Withdrawing it is still `…/close` (its author,
  or an admin there on their standing role);
- applies as one change when approved (`…/apply`), and only if no key it touches changed since it
  was opened (otherwise it is `stale` and must be refreshed), and only while its author may still
  make each change it carries, as they are now (their person; a person's token stands for them even
  once it ends): one who left the project, was narrowed or demoted, or whose token with no person
  was revoked makes it `stale` (409 naming them), whatever its approvals or a bypass: the
  approvers vouched for a change from someone on the team;
- can be applied without approvals by a caller with `admin` passing `{"bypass": true, "reason":
  "…"}` (`roll secrets requests apply ID --bypass --reason …`). With a **`bypass` list** on the
  environment's protection (`{"bypass": ["usr_…", "group:<id>", "role:owner"]}`, at most 50; a role
  is that role or higher), only those on it may, as they are now; without one, the environment's
  standing admins, as before. An empty list lets nobody bypass. The reason is required (a 400
  without one; at most 500 characters) and the audit log's `approval.bypass` row carries it
  ("applied req_… without approval: <reason>"); a rollback's `bypass` takes one the same way, and
  the same list. Either is a standing admin's from their signed-in session or the operator's token
  (403 for an elevation; 403 `needs_session` for any other token, `roll login`'s too, and for a
  call through roll's MCP server even on the admin's own session). The
  dashboard asks for it in a confirm step, never on a plain click;
- names its author as the audit log does: `by` is an admin's session as its person (`usr_…`), a
  token as itself (a request an admin opened before this was recorded as `operator` and answers
  its person), `author` the person it counts as on approvals (a person's own token is them), and
  `yours` says the caller opened it, so a client offers them no Approve (the API refuses their
  review: "the author of a request can't review it"). The dashboard shows the project member's
  handle for a `usr_…` and "waiting for another person" to its author;
- shows a reviewer each item's value diff inline, masked until that row's reveal:
  `…/requests/{id}/values?key=K&path=/f` answers that one item and audits only its key.

Rotation of a managed link and dynamic leases on a protected environment don't need approval: they
don't change what the secret is, only its credential.

A **personal value** is no part of a change request, and needs no approval. A request shows its
reviewers what they approve, and a personal value's key is its person's alone; and an approval
guards what the environment's readers and runtimes get, which a personal value never reaches. So:

- a write of only the caller's own personal values applies at once, in a protected environment
  and under a folder's change policy, on the caller's own `write` there (a typed key's rule,
  references and every other check on a write still apply);
- a batch that also changes a shared key is 409 `approval_required` as a whole, as before, and
  the request the client then opens with the same operations (`POST …/requests`) carries the
  shared ones only: its personal ones are written as the caller's own change, in the transaction
  that opens the request (both or neither);
- `POST …/requests` with nothing but personal ops is a 400 that says to set them directly;
- `…/requests/{id}/values` never opens a personal value for anyone but its person. A request
  opened before this that holds a personal op shows that item to its author alone, and applying
  it is 409 `stale`.

**Change policies per folder**, as Infisical's approval policies on secret paths: a folder of an
environment that isn't protected as a whole can still take changes only through approved requests.
`PUT …/environments/{env}/folder-policies?path=/payments {approvals?, approvers?}` (admin;
`approvals` 1–10, 1 by default; 200 per environment, never on an ephemeral one; `roll secrets envs
protect staging --folder /payments [--approver …]`, `unprotect --folder`; the folder bar's "Require
approval" in the dashboard) covers the folder
and every folder under it; `GET` lists them and `DELETE ?path=` removes one. A write that touches a
covered key answers 409 `approval_required`, naming the folder, and the rest of the environment
takes writes as before. A request's **gates** are the environment's policy (when it's protected)
and every folder policy covering a key it changes; each needs its own approvals from its own
approvers (`gates: [{path?, approvals, approvers?, approved}]` on the request), a reviewer must be
an approver of at least one of them, and applying checks the gates as they are then (a policy added
after the approvals still has to be met). Every way to change a covered key goes through a request:
writes, deletes (deleting a covered folder, or one holding one, is refused; deleting an environment
with a folder policy in it opens a change request whose gates are its folder policies, as a
protected environment's delete does), a promotion (it opens a request), and setting a covered
folder's imports is a standing admin's decision, as on a protected environment (below). A
reviewer needs `admin` on each folder the request changes (a folder's own admin reviews its
folder's requests), and a review counts only for the gates whose scope its reviewer is admin of:
an admin of `/payments` approves for `/payments`' gate, never for a protected environment's own
(`gates` on each review); applying checks the gates in the applying transaction, and a bypass of gates
that aren't met is audited. Backups carry folder policies, and each environment's protection with
its `approval_ttl_days` and `bypass` list (a backup from before them restores the defaults: 7 days,
the standing admins), and a restore sets them last. Only who
may change what is per folder: reading (untrusted readers, exposure in health) stays the
environment's.

**Time-boxed elevation for people (decided 2026-12-02, built).** This is the design in docs/members-v1-1.md, with option (a) of each of
its open decisions (docs/permissions.md, "Time-boxed elevation for people", has the routes):
- **D13, off by default:** a project admin enables an elevation policy per project.
- **D14, approvals:** 1, or 2 when the elevation reaches a protected environment, as change
  requests count them.
- **D15, admin accounts:** they may approve, as the operator anywhere.
- **D16, what an elevation counts for:** doing the work only, never deciding for others (reviews,
  accepts, `approve-run`, approvers, members, tokens, decoys, break-glass, an environment's
  rename, a restore that sets any of those, lifting a freeze).
- **D17, length:** 8 hours by default, at most a day.
- **D19, who it reaches (decided 2026-12-03):** the person's sessions and `roll login`; their other
  tokens (CI tokens, agents' connections) act within their standing role. What roll secrets issues
  under one (a dynamic lease, a one-time share) ends by its `until`, and each start and end is an
  `elevation.start` / `elevation.end` row in the project's chain.

Why: least privilege until someone asks for more, the same approval count as change requests, and
no way for an elevation to approve its own escalations. These are Infisical's access requests',
Akeyless's and Vault's control groups' defaults, or stricter. Each one can be loosened later
without a migration.

### Step-up

A protected environment's protection can ask a signed-in person's session for a **recent sign-in**
before the riskiest things, as AWS's `aws:MultiFactorAuthAge`, Vault's step-up MFA on paths and
GitHub's sudo mode do: `PUT …/environments/{env}/policy {"protected": true, "step_up": true}`
(absent keeps it; off by default, so nothing changes for an existing project; `roll secrets envs
protect production --step-up`, the environment's "Recent sign-in" switch in the dashboard). Recent
is roll accounts' sudo mode (docs/accounts.md, "Sudo mode"): the session's sign-in, or a
confirmation since with a passkey, an authenticator app or an email code, in the last two hours.
rolld's gate resolves the session on every request and carries until when it's fresh
(`roll_auth::SignedIn::fresh_until`); nothing caches it. roll secrets' policy's
`step_up_protected` ("Guardrails") asks it of every protected environment.

- **What asks for it there:** every reveal (a value, a folder's values, a version's, a TOTP code,
  a resolve, a diff, a change request's values, a share made from it, an export, a promote or a
  reference reading from it, and a value another folder imports from it); a backup of the project
  and anything else that reveals over the whole project (a transit key's decrypt and data keys, an
  SSH user certificate, a whole-project share), when any of its environments asks; applying a
  change request or a rollback without approval; purging a key's history; deleting the
  environment; a workload identity's rules that would reveal there; and turning step-up off or
  unprotecting the environment, so a stale cookie can't loosen it first.
- **Writes there:** an overwrite can point an app somewhere else (`DATABASE_URL` at someone else's
  database), which can be worse than a reveal, so every change of what a key resolves to asks it,
  in the same window as a reveal: setting a value (one or a batch, a link, a TOTP seed, a decoy),
  deleting a key or a folder's keys, moving a key, an import of a `.env` file, a promote into the
  environment (its source is a reveal already), a rollback or a point-in-time restore of it, a
  backup restored into it, and applying a change request, of whoever applies it, at the apply
  (with or without its approvals). It's asked in the change's own transaction
  (`Caller::need_fresh_write` from `write::apply_approved`, which every value write goes through),
  after the protection's `approval_required` and a request's approvals: only a change that's
  about to land asks. Changing what a folder imports asks too, and so does opening a secret
  request there, whose answer is written later as its asker (a registration, above), and renaming
  the environment, which re-points everything that reads it by its slug at whatever takes the name
  next, as unprotecting it would. A write that
  only edits a key's comment, tags or expiry is the same route and the same change as a value's,
  so it asks as well. Not asked: opening, approving or commenting on a change request (no value
  moves; the personal values a request carries for its author are written when it's opened, and
  those ask), roll's own changes whose values no caller chose (a rotation, references rewritten
  after an environment's rename), and writes in an environment that doesn't ask (unprotected, or
  protected without step-up under no `step_up_protected`).
- **Registrations that reveal later, as their maker:** what runs later at the maker's rights with
  no session to ask (the sweep, a product's read), so the session that registers it is asked
  instead, through one check (`Caller::need_registration`): making a sync or editing its target,
  resuming one and forcing its push (`POST …/syncs/{id}/run`), for the sync's environment; binding
  a `roll://` reference (`bind_ref`, `bind_ref_runtime`: roll apps' variables, a product's
  credential) for the referenced environment; binding a key to hosts for placeholders (`PUT
  …/secrets/{key}/hosts`); sharing a folder with another project (an export); and adding a gateway,
  which relays the project's registered credentials, when any of the project's environments asks.
  A share, a backup schedule, a workload identity's rules and a product registering a reveal
  (`register_reveal`) already ask as reveals. A registration made before step-up was turned on
  keeps working, as a token made then does: turning it on asks the next time someone makes, points,
  resumes or runs one. What issues new credentials rather than revealing values (rotators, outside
  databases, clouds' and vendors' registrations, ACME and EST bindings, audit sinks) isn't asked. roll-access asks roll
  secrets before a session changes a token's rules, lifetime or `ask_otherwise`, consents to a
  connection (a device's too) or approves an OAuth step-up whose rules could reveal there
  (`Access::step_up_for`, which asks it of any rules that reveal or administer anything too,
  docs/permissions.md "Step-up"; answering 403 `reauth_required` as making a token does: making one from a
  session asks for a recent sign-in whatever its rules).
- **Who it asks:** a person's session, theirs or an admin account's (which acts as the operator).
  Never anything without a session: the operator's token, a roll-access token (`rlt_…`, a project's
  token, `roll login`'s connection), a workload identity's login, roll's runtimes. A token was
  made or widened from a fresh session (above), and an `ask` on a protected environment already
  takes a fresh second factor from whoever approves it (docs/permissions.md, "A fresh second
  factor").
- **The refusal:** 403 `step_up_required`, saying what was asked and to confirm it's them
  (`GET /v1/accounts/me/reauth` says how); never a value. The dashboard opens its "Confirm it's
  you" dialog and runs the call once more when it's confirmed (`withReauth` in `lib/reauth.ts`,
  which every secrets call goes through). The CLI says to do it in the dashboard: roll has no
  reauth in the CLI, and the CLI's own login isn't asked.
- Setting it takes what setting the protection takes (a standing admin's session, or the
  operator), is audited with it (`environment.policy`, "step-up on" or "step-up off"), comes back
  with a restore, and under `step_up_protected` it can't be turned off (403 naming the policy).
  `Environment.step_up` says whether it's asked there now, by the protection or the policy.

### Approved reveals

A protected environment's protection can make each reveal a person makes there wait on **another
person's approval**, as Vault's control groups do for chosen paths: `PUT …/environments/{env}/policy
{"protected": true, "reveal_approval": true}` (absent keeps it; off by default; `roll secrets envs
protect production --reveal-approval`). Change requests and roll-access's `ask` rules put a second
person in front of writes and of tokens; without this, a person whose role may reveal in production
reads any key there alone.

- **What waits:** every reveal there (a value, a folder's values, a version's, a TOTP code, a
  resolve, a diff, a change request's values and the value a move carries from its source, a
  promote or rollback that reads it, a share made from it, and what roll apps shows of a service's
  values: `…/variables/values`, a shell, a job's output), and every value that lives there and
  reaches a reveal elsewhere (an import, an ephemeral environment's base, a reference, another
  project's share): it's asked where the value lives. A backup of a project with such an
  environment is refused outright (no request covers a whole project): the deployment's operator
  token makes those.
- **Lasting access waits on its own kind of approval.** A registration that reads the environment
  as its maker later is lasting access, which **a look approval never pays for**: a sync made,
  edited or resumed (whatever its kind), a `roll://` reference bound for a product (roll apps, roll
  MCP's gateway…), a workload identity's rule that reveals there (made, enabled again, or brought
  back by a restore; the rule's own folders are what's asked), hosts a key is bound to, a folder
  shared with another project, and a gateway (in each environment that asks). It answers 403
  `lasting_approval_required`, carrying the registration as `lasting: {registration, name,
  environment, paths, keys?, to}` (names and places, never a credential). The person opens a
  **lasting** request with it as it is: `POST …/reveal-requests {"kind": "lasting", "lasting": …,
  reason}` (`roll secrets -e production reveal-requests open --lasting '<it>' --reason …`, or the
  dashboard). The approver sees what it is in roll's words (`what`: "a github sync pushes
  production:/ to acme/web until it's removed", "workload identity ci may read, reveal
  production:/api until it's removed"), made from the definition, not from anything the person
  wrote. The approval is bound to that definition by a digest computed the same way when it's
  opened and when the registration is made again: one approval pays for exactly that registration,
  once, within the hour. A look approval never stands in for it, nor it for a look. A rule over
  every environment needs one in each environment that asks. Registrations made before the
  protection was turned on **keep running**: turning it on revokes nothing (its audit row counts
  them: "reveal approval on (3 registrations made before it keep running)"); review them in
  what reads the environment as people (below) and stop the ones you don't want.
- **Reviewing lasting access.** `GET …/environments/{env}/lasting-access` (`roll secrets envs
  lasting-access production`; the dashboard's environment settings, "Reads as people" under the
  "Approved reveals" switch) lists every registration that reads the environment later as a
  person: its maker is a person (`usr_…`) or a token of theirs. That's its syncs, the workload
  identities whose rule reveals there, its keys bound to hosts, its folders shared with other
  projects, and the project's gateways. Each row is the registration as a lasting request names
  it (`lasting`: kind, name, folders and keys, and where values go: a sync's target with its URLs
  by host only, the hosts, the project; never a credential), `what` in roll's words, its maker and
  the person behind them, when it was made, whether it reads now (`active`: a paused sync or a
  disabled identity doesn't), and **the lasting approval it was made under** (`approval`, the
  reveal request's id) or none: made before approved reveals were turned on there, or while they
  were off. Those come first. Each registration records its approval in its own write, and a
  later edit, resume or enable replaces it. Only the environment's standing admins see it, the
  people who decide its reveal requests (an elevation doesn't show it), and the operator: 404 to
  anyone else. It changes nothing. Its approvers act on a row through the registration's own
  route, audited as always: pause a sync, disable an identity, unbind a key's hosts, unshare a
  folder, remove a gateway. References a product bound (`roll://`, read as its maker) are that
  product's to list, so they're not here: each read is audited as `secrets.resolve`, naming its
  maker.
- **Copies out of it.** A person whose reveals wait there can't promote its values into an
  environment that doesn't ask (403): they'd read them there alone. Into another environment that
  asks, the promote uses an approval as any reveal does; its plan (`dry_run`) shows
  fingerprints only, so it asks that one covers it and uses none. The deployment's operator token
  still promotes anywhere.
- **Who waits:** a person, through their session (a member's, or an admin account's), or a token of
  theirs (`rlt_…` they made, `roll login`'s connection): their token acts as them, as step-up's
  maker rules count it. **Never a machine**, which can't wait on anyone: roll's runtimes (roll apps'
  injection, previews, checks), syncs and everything else roll runs as its maker, a workload
  identity's login (`roll run` in CI), and a token made with no person behind it. Nor the
  deployment's own operator token: it's the deployment's operator, who can turn the protection off
  anyway, and each of its reveals is audited as always. This guards people reading, not the code
  they deploy: a developer who can deploy code that reads production can read through it, as with
  Vault.
- **The flow:**
  1. The reveal answers 403 `reveal_approval_required`, saying how to ask; never a value. The
     person opens a **reveal request**: `POST …/environments/{env}/reveal-requests {path?, keys?,
     reason}` (`roll secrets -e production reveal-requests open DB_URL --reason …`, or the dashboard).
     It names a folder (`/` by default) and its keys, or with no `keys` every key in the folder and
     the folders under it (what a folder's values, `roll run`, need). Only what they may reveal
     already: an approval never widens their access (403 otherwise). At most 10 waiting per person
     and environment; each waits a day, then it's `expired`. It's bound to the credential that
     asked: one asked from a session is used only by that person's sessions, one asked by a token
     only by that token (`by` says which).
  2. Who may approve the environment's changes is mailed (as for a change request: its approvers,
     or with none named its admins and owners; never the requester; names and the reason, never a
     value; the mail names who asked, through which token if one). One of them approves or denies
     it: `POST …/reveal-requests/{id}/approve|deny {note?}`
     (`roll secrets -e production reveal-requests approve ID`), an admin of its folder on their standing role
     (an elevation never decides for others) named by the environment's approvers or a folder
     policy covering it, from their own signed-in session or the operator's token (403
     `needs_session` for any token or a call through roll MCP). **Never the person it's for**,
     through any session or token of theirs (403). One approval is enough.
  3. The person's next call that reveals what it names **uses it up**: the call's reveal checks
     and every value it hands out count it, and the next call needs a new approval. An approval
     waits an hour for that call, then it's `expired`. Once is the safer choice: a window would let
     a request for one look become an afternoon's reading. It's used last, once the call has
     values to hand out: a call refused for anything else (429 over the read quota, a sensitive
     key, a missing one) leaves it unused, and so does a check that hands nothing out (a 304, a
     delta read with nothing new). Where several cover one reveal, the narrowest goes first (named
     keys before a folder, a deeper folder before a shallower one), and one this call already used
     before any. roll apps asks once per request, so one approval covers its whole answer
     (`…/variables/values` reads the service's folder, the environment's root and what its
     references reach). In a read region using one is a write, so the request is served at home.
     `roll run --watch` says at start that it stops at the next change: each read needs its own
     approval.
  4. Every step is an audit row: `reveal_request.open`, `reveal_request.approve` or `.deny`, and
     `reveal_request.use` beside the reveal's own row; key names only, never a value or a reason.
- **Turning it on or off** is part of the protection: what setting the protection takes (a standing
  admin's signed-in session, or the operator), audited as `environment.policy` ("reveal approval
  on" or "off"). Turning it off, or unprotecting while it's on, always asks a recent sign-in (403
  `step_up_required` for a stale session, whether or not step-up is on there), and the
  environment's approvers are mailed at once, through the same queue as requests' mails.
  Unprotecting ends it; a restore brings it back with the protection.
  `Environment.reveal_approval` says whether it's asked there now.
- Why per environment and not per key: an environment's protection is already where who-decides
  lives (approvers, bypass, step-up), and it's set only by a standing admin's own session. A key's
  tags are any writer's to change, so a per-key switch would be one a writer could flip off; a
  request already names the keys a person needs, so the approver decides key by key anyway.

### Guardrails

Every floor above is a project's own, and each project's admin can lower it. **Guardrails** are
one server-wide policy of floors that every project may only tighten, as `.roll/review.yaml` only
tightens a repo's settings (Infisical's project templates and governance models, AWS's SCPs over
Secrets Manager, Doppler's workplace-wide environment rules). `PUT /v1/secrets/policy` (the
operator, or an admin account; `roll secrets policy set`, Terraform's `roll_secrets_policy`)
replaces it, and a floor left out has none:

- `production_approvals: n` (0–10): every project's `production` stays protected with at least
  `n` approvals. A `PUT …/environments/production/policy` below it is refused, and so are deleting
  `production` and renaming it away; renaming an environment onto `production` needs it to meet
  the floor first.
- `leaks_rotate: "managed"`: every project's `leaks.rotate` stays `managed`.
- `sync_kinds: [kind…]`: the only sync kinds a project may make through roll secrets (`[]`: none).
  A product's own syncs (roll search's inference endpoints) aren't a project's choice and aren't
  covered. Each name must be a kind this server offers.
- `no_stored_cloud_keys: true`: no new sync signs in to AWS, Google or Azure with a key stored in
  roll where it could sign in without one (the project's AWS role, workload identity federation, a
  federated credential: "Syncing without a cloud key").
- `max_token_days: d` (1–3650): a roll-access token whose rules reach roll secrets (a `secrets`
  rule, or `*`; a project's tokens, scan-only ones for a pre-receive hook included) lives at most
  `d` days. roll-access makes and changes every grant, so it asks roll secrets
  (`Access::lifetime_cap`, through `Access::meets_policy` with its own `max_days`,
  docs/permissions.md) on every path that writes a grant's rules or lifetime or issues it a new
  secret. A token's make, change and rotation, and a machine client's make and rotation, are
  refused past it (set `expires_at`). What a person allows a client ends within it instead: an
  MCP client's consent (and a device's) gets an end `d` days away when it asked for none or a
  later one, and a step-up brings the connection's end forward (both consent screens say so). An
  approval remembered for good, or for longer, on a secrets rule is remembered for `d` days. An
  enterprise app's connection lives `d` days (a day when roll's policy requires an end and names no
  length) and is made again at the next sign-in after (one made
  before the policy is replaced then). A gateway's long-lived token is refused under it (log the
  gateway in through a workload identity instead). roll-access's `tests/policy_callers.rs` fails
  on a new writer that doesn't ask. Workload identities' logins and bootstrap tokens last 60
  minutes at most anyway. A machine identity's bootstrap token whose credentials would live longer
  is refused, and each
  machine credential issued after the policy (an exchange or a refresh) lives at most `d` days,
  whatever its chain was made with.
- `no_breakglass: true`: no project lets a push past its pre-receive hooks ("On the git server: a
  pre-receive hook"). Setting a project's `breakglass` list to anyone is refused, and so is every
  `git push -o breakglass` (audited), whatever a list made before the policy says.
- `step_up_protected: true`: every protected environment asks a person's session for a recent
  sign-in, as its protection's `step_up` does ("Step-up"); a protection can't turn it off.
  Turning the floor off asks the session that does it for a recent sign-in too.

Each write the policy covers reads it in its own transaction, on the request as parsed. A write
that would go, or stay, below a floor answers 403 naming the policy and the floor: `roll secrets'
policy (GET /v1/secrets/policy): production stays protected with at least 1 approval; a project
may only tighten it`.

- **New projects are born at the floors.** Their `production` is protected with
  `production_approvals` approvals, and their `leaks.rotate` is `managed` when the policy says so.
  A `production` environment made later is born the same way.
- **A restore comes back within the policy.** A backup's lower `production` comes back at the
  floor, its `leaks.rotate` as `managed` and its `breakglass` list as no one under
  `no_breakglass`, each with a warning. A sync the policy rules out
  (its kind, or a stored cloud key) isn't restored, and the warning says which floor stopped it.
- **Existing projects aren't rewritten.** Each project's Health lists how far it is from the
  policy (`off_policy`), and the next write to each setting must meet it. `GET
  /v1/secrets/policy/report` (the operator's and admin accounts'; `roll secrets policy get`, and
  the Guardrails section of Health in the dashboard) lists every exception at once: each project
  below a floor with those findings, and roll-access's grants with a secrets rule made before
  `max_token_days` that live longer than it from now or never expire (not workload logins, decoys
  or ones waiting for an admin). Grants aren't cut off at use: revoke or rotate them from there.
- **Who sees it.** Setting the policy is audited in every project's log (`policy.set`, the floors
  as its summary). `GET /v1/secrets/policy` is the operator's and admin accounts' too, and the
  dashboard's Health view shows them the floors read-only. A member sees each floor in a refusal
  and in Health. roll MCP has no tool for it: changing a floor for every project is a person's
  call.

### Audit log

Every read of values and every write is recorded: time, who (`actor`: a person's `usr_…`,
`token:tok_…`, `app:…`, `operator` for the deployment's own token), action, environment, path,
keys, a summary and the client address (as rolld's gate saw
it, MCP's calls included; else the peer's, or with `ROLL_CODE_TRUST_FORWARDED_FOR` the last
`X-Forwarded-For` entry, the one the trusted proxy appended: earlier ones are the client's to
write). A value never is. A request that roll-access's gate let through because a person approved
it (a token's `ask`, approved once or remembered for a while) also names the approval: its id, who
approved it (in order: two people when a policy asks for two), and until when a remembered rule
allows it. The dashboard's audit log and an environment's
activity show it as "approved by …". This is how roll secrets does access requests (a time-boxed
`reveal` an approver grants, as Infisical's and 1Password's): a token that asks for `reveal`.
Listing metadata isn't audited. Revealing, exporting, resolving and every write are.

**When a read's row can't be written.** A write and its audit row commit together, or neither
does. A read of values is answered first and its row written beside it, so by default a read whose
row can't be written (the database failing, the log's head refused) still answers, and the failure
is only in rolld's log: such a read goes unaudited. `ROLL_SECRETS_AUDIT_REQUIRED=1` (rolld's
environment; `on`/`true` too, off unless set) makes reveals, exports, resolves, request reveals,
one-time codes and backups answer only once their row is committed, else 503 `no_key` ("the read's
audit row couldn't be written"), as Vault refuses a request no audit device logs. Reads are still
written in batches, so it costs a wait on the batch, not a transaction each.

**One key's rows** (`GET …/audit?key=K`) come from an index written with each row, not a scan of
the project's log; rows from before the chain began (they have no `seq`) aren't found by key.

**An admin account's session** acts with the operator's rights but is recorded as its person:
`actor` is their `usr_…`, and `as_operator` is `true` (in CSV, an `as_operator` column), so the row
still says it had the operator's rights. Vault's audit entries name the token's entity whatever its
policies (`auth.entity_id`, `auth.display_name`,
https://developer.hashicorp.com/vault/docs/audit/schema), and Infisical's name the user
(`actor.metadata.userId`, https://infisical.com/docs/documentation/platform/audit-logs). So read
alerts count each admin apart, reach and insights name who read, offboarding and health find an
admin's backups, an SSH certificate's key id names them for sshd's log, and the events feed,
audit sinks and exports say who did it; `actor=usr_…` finds what one admin did. `operator` is the
deployment's own token (`ROLL_ADMIN_TOKEN`, no session) alone. Rows written before this say
`operator` for every admin and stay so (the chain covers them): their readers take them as they
are, so an old row counts toward the operator's alerts, not an admin's. The other columns that say
who did something name the person the same way: a change's `by` (the history, `GET …/changes`), a
value's `updated_by` and a version's `by`, and a revalidation is looked up by its person, so it's
one row a day for an admin's session too. `roll secrets audit` marks such a row `usr_… (as
operator)`. A backup's row from the
last of them may keep its person beside it (`taken_by`, outside the chain), which offboarding,
health and reach still read.

**A personal value's write** is recorded in a row of its own, apart from the row for the shared
keys of the same change, and that row is its person's alone: `GET …/audit` and its exports leave
it out for everyone else (another member, another admin's session, a token, whoever made it), as
the change view and the events feed do. The key of someone's override is named to nobody else.
The row is left out whole, never answered with its keys masked: the chain covers every field of a
row, so a masked row in an export would read as `edited`, where a missing one is a gap, as in any
filtered export. Two callers read every row:

- the deployment's operator token, whose export (`audit --format jsonl`) is the one that verifies
  offline from end to end;
- `GET …/audit/verify`, which walks the stored chain whoever asks, and answers no row.

A person's own export has their rows and gaps at other people's. An audit sink still receives
every row in order (making one is `admin`, and audited): a SIEM's copy has to verify. Rows
written before this named a change's shared and personal keys together and stay as they are.
What reads a personal value (`secrets.reveal`, `secrets.export`) is recorded as any read, naming
the keys read.
`GET …/audit?env=&key=&actor=&action=&before=&limit=&digests=` reads it newest first (`digests=false`
leaves out roll's hourly signed digests, as the dashboard's list does). Rows are kept for 400
days, and each project's rows are a hash chain roll signs hourly ("Tamper evidence" below).

- **Export**: `GET …/audit?format=csv` or `format=jsonl` (with the same filters, `since` too)
  answers up to 10,000 rows as a file.
- **Streaming to a SIEM**: an audit sink (`POST …/audit/sinks {url, from_start?, format?, token?}`, `admin`) is a
  public HTTPS URL that receives the project's new rows in order, in batches of up to 200:
  `{sink, project, events: AuditEntry[]}`, signed like syncs and every roll webhook (`X-Roll-Sink`, `X-Roll-Timestamp`,
  `X-Roll-Signature-256: sha256=HMAC(secret, "ts.body")`, `X-Roll-Delivery`; the `whsec_…` secret is shown once and kept
  sealed). Each sink keeps a cursor; the sweeper claims a sink in a write before delivering, so no
  two nodes send one batch. Deliveries go through the same `PublicOnly` client as syncs. At most 10
  sinks a project.
- **Delivery.** Sinks have tasks of their own in rolld (four on the lease holder), apart from
  notices, syncs and backups, so a slow SIEM holds up nothing else and one tenant's endpoint holds
  up one task for at most its timeout. Each pass takes the due sinks longest-waiting first, and
  drains a sink that's behind batch after batch for up to 5 s (the pass for up to 20 s), renewing
  its claim at each batch. A failed batch is sent again after 1, 2, 4… minutes, at most an hour
  apart, and no sooner than an endpoint that answered 429 or 503 with `Retry-After` (seconds or a
  date) asked, up to that hour: a peer's header never sets a longer wait; the sink's `status` is `error` with its `error` (the host and what failed, never the URL),
  `failing_since` and `retry_at`, and health says `sink_failing` once it has failed for 30 minutes.
- **A test event**: `POST …/audit/sinks/{id}/test` (`roll secrets sinks test ID`, the dashboard's
  send button) sends one event (`action` `sink.test`, `"test": true` beside `events`, no audit row in
  it) as a batch goes, and answers `{ok, error}`; one that was taken is tried again at once. It is
  audited (`sink.test`).
- **Pause and delete.** `PATCH …/audit/sinks/{id} {paused}` (`roll secrets sinks pause|resume ID`)
  holds a sink and later resumes it where it stopped, nothing skipped. A delete (`rm`) is the last
  thing a sink sees: it first takes every row up to its own `sink.delete` (rows just written too:
  they were all in before it), then goes, listed as `closing` until then; a pause likewise stops
  after its own `sink.pause`. Either gives up after 10 minutes if the sink can't take them (a closing
  one then goes); deleting a closing sink again drops it at once. So a SIEM always learns that its
  stream was stopped, and what happened just before. Alert on silence too: the hourly
  `audit.digest` rows are the heartbeat ("no `audit.digest` for 90 minutes").
- **In a SIEM's own format**, as Doppler's and Infisical's log streams offer: `format` `splunk`
  (HTTP Event Collector: one event per line, `time` in seconds, `sourcetype` `roll:audit`,
  `Authorization: Splunk <token>`), `datadog` (the Logs intake: a JSON array of logs, `message` the
  summary, `ddtags` the project and action, `DD-API-KEY`) or `bearer` (roll's JSON with
  `Authorization: Bearer <token>`, for other collectors). The `token` is sealed with the project's
  key and never shown again (`roll secrets sinks add URL --format splunk` reads it from stdin);
  such batches carry it instead of roll's signature, and each event names its project.
- **Into a roll bucket**: a sink whose URL is `bucket:<name>`, a bucket on the project's own canvas
  (any other is refused, and a bucket moved off the canvas later gets nothing more: it's checked at
every delivery), writes each batch as an object `roll-secrets/audit/<sink>/<delivery>.json`
  there, through roll storage in process: a compliance archive with the bucket's own lifecycle,
  versioning and Object Lock. A retried batch is the same delivery, so it writes the same object
  again, never a second one.
- **Into roll search**: a sink whose URL is `search:<cluster id>/<index>`, a cluster on the
  project's canvas (checked the same way), indexes each event as a document through the cluster's
  bulk route in process, its id the audit id, so a retried batch writes the same documents again;
  each names its project. Search and dashboards over the audit log with roll search's own
  Kibana-compatible API. A per-document error (a mapping that refuses a field) fails the batch,
  which is sent again later.
- **Into a roll stream**: a sink `stream:<stream id>/<topic>` (a stream on the canvas, checked at
  every delivery like a bucket) produces each audit event to that topic as one record, keyed by its
  audit `id`, through roll streams in process: consumers react as it's written. A retried batch can
  produce an event again, so a consumer dedupes by key.

### Events

`GET …/events?after=<seq>&limit=&kinds=&environment=` is what happened in a project that someone (an
agent, a script) acts on, in order after a cursor: a follower asks with its last `next` instead of
polling health or the audit log. roll MCP's Events serve it as `secrets.event` (poll, push and
webhooks, with a `project` argument; docs/mcp.md, "Events"). It answers
`{events: [{seq, at, kind, environment?, key?, data}], next}`; `?latest=1` (never with `after`: 400)
answers `{events: [], next}` at the head, for a follower that starts from now. `limit` is 1–500
(default 100).

The dashboard's Events tab (`components/secrets/events.tsx`, `lib/secrets-events.ts`) is a person's
view of it. It opens at `?latest=1` and polls after that `next` every 5 s while it's in view,
following each `next` as answered. The feed only reads forward, so the tab goes back by windows of
chain rows before the oldest row it holds: `after=hi-w` up to `hi`. A window of 500 rows or fewer is
answered whole. A wider one whose `next` falls short of `hi` is narrowed and read again, so no
events are skipped. The kind chips and the environment filter are `kinds=` and `environment=`.

**The cursor.** An event is an audit row that carries one (`audit.event`, `audit.event_data`), so
`seq` is the row's number in the project's chain ("Tamper evidence"): taken from `audit_heads` in
the row's own write, under the head's row lock (on Postgres a second writer waits for it, or loses a
serializable race and runs again; on SQLite there's one writer). Rows therefore commit in `seq`
order, and a follower past 7 has already been able to see 6. Never number events from a Postgres
sequence: sequence values commit out of order, and a follower would skip one forever. The feed reads
the head (`audit_heads.seq`) before the page, and reads only rows up to it: every row up to the head
has committed, and a row committed after it is past it. `next` is past the rows read, the ones a
filter or the caller's grant left out too, and a page short of `limit` answers `next` at the head, so
a follower of a rare kind (`secret.leaked`, while every write is a `secret.changed`) never walks the
same rows twice. A kind filter is an index range (`audit_event_kinds`: project, event, seq). The
event's kind and data aren't in the row's hash;
the row is. `nodes.rs`'s `two_nodes_writing_events_never_leave_a_gap_a_follower_has_passed` checks it
on Postgres.

**Being told.** A person can ask to be told of a project's events where they already are: "tell me
in Slack when production's secrets change, a rotation fails or a leak is found". A subscription is
the person's own: `POST …/notifications {kinds?, environment?, channel}`, with `kinds` as the feed
takes them (exact, or a family as `rotation.*`; none is every kind), `environment` (they must read
it; a token of theirs must read all of what it subscribes them to, the environment it names or
else the whole project, since they're told as themselves and not as the token), and `channel` one of `{slack: {install, channel}}`, `{discord: {install, channel}}` or
`{email: "own"}`. Mail goes to their own account's address, never to one anyone names (roll
accounts' mailer, as roll apps' notifications). A Slack or Discord channel goes through one of roll
code's chat installs (docs/code/chatops.md), and only an install of the person's own roll code
owner: the person manages it, so they're one chat ops lets drive roll from it. The dashboard's
Events tab has a "Notify me" menu (`components/secrets/notify.tsx`, `lib/secrets-notify.ts`): the
kind chips and environment, starting from the tab's filter, then a channel. It lists the person's
subscriptions, or the project's for its admins, each removable. `GET …/notifications` lists the
caller's own (every one in the project for an admin of it), and `DELETE …/notifications/{id}`
removes one of theirs (an admin, any). Creating and removing one is in the audit log.

Delivery follows the feed as any follower does. A subscription keeps a cursor, starting at the
head when it's made. The lease holder wakes on new events and retries. Its worker takes up
to 200 subscriptions with new events (the project's newest row with an event, `audit_heads.event_seq`,
past the cursor: reads move the audit head but carry no event, so they make none due; one behind only
by rows without an event is taken at most every 15 minutes), the longest waiting first (`due_at`: when each was last taken,
or its retry), and claims each in a write (a hold, compare-and-swap on its cursor). A pass sends at
most 200 messages, and one subscription at most 20 events or 10 seconds of sending; the rest go on
the next pass, so no subscription holds a pass or starves the others. It reads the events after the
cursor through the feed itself, as the person is now (`person_caller`: their session's grant at that
moment, an admin's account as the operator), so every event is asked of their rights exactly as the
feed asks a reader. Each delivery is claimed in its own write before it's sent, and the send is
outside every write. The cursor moves to the event's `seq` once it's sent, and to the page's `next`,
exactly as the feed answered it, once the page is done. Someone who can no longer sign in or read
the project gets nothing, and their subscription is `disabled` with why (`member_changed` disables a
removed member's at once). So is one whose install is no longer theirs. A send that fails is tried
again after 1 and 5 minutes. Then that event is skipped, and the subscription shows the error
(`error`, `error_at`). A message names the kind, the project and environment, the folder and keys,
the actor and how (`via`, `reason`, `state`, `repo`, `sync`), with a link to the Events tab. It
never holds a value or a hash of one. Nothing is sent from a request.

**Filtered by the route.** `kinds` (exact, or a family as `request.*`) and `environment` (which needs
`read` there) are applied here, and every event in an environment the caller may not read (its
grant asked for each one, as the audit log does) is left out, so roll-access lets a token limited to
some environments call it (`filters_itself`). `decoy.used` is only for those who see decoys. A
deleted project's feed stays readable through its recovery window, so a follower sees
`project.deleted` and `project.recovered`.

**Never a value.** `data` holds names, ids, versions, counts and reasons, and always `actor`; `path`
and `keys` (when there's more than one; one is `key`) come from the row. Never a value, a hash of
one, or its length.

**Value changes.** Every change to stored values (`apply` in `write.rs`, which every write, import,
restore, request, promote, rollback, rotation and environment rename goes through) carries its event
in its own audit row: one per change, never one per key, so a bulk write of 40 keys is one
`secret.changed`. `via` says how it came about: `write`, `import` (a `.env` file), `restore` (a
backup), `answer` (a secret request answered), `request` (a change request applied), `promote`,
`rollback`, `rotation`, or `rename` (references to a renamed environment rewritten). A change across
folders (a batch whose operations name their own folders, or its rollback) is recorded at path `/`, and its event names its keys by
folder (`folders: {"/dashboard": ["DB_URL"], "/db": ["X"]}`, names only): a reader of any one of those
folders sees it, trimmed to the folders it may read and their keys (`keys`, `deleted`, `versions`,
`folders`), so it never learns a key's name in a folder it can't read. Live and dynamic
links store no value, so a resource's own credential changing is no `secret.changed` (a live link's
`rotate` is `rotation.succeeded`). A personal value's write is no event either: nothing anyone
else reads moved, and a change that also wrote shared keys names only those. Keys have no trash: a deleted key's versions stay in its history
(its value until retention or a purge), and a rollback brings it back. Role changes in a project are
roll-workspace's records, not secrets' audit rows: they're the workspace's own feed
(docs/workspace.md, "Events"; roll MCP's `workspace.event`).

| Kind | When | `data` |
| --- | --- | --- |
| `secret.changed` | a change added, changed, linked or rotated stored values (a change that only edits comments, tags or expiry isn't one) | `via`, `change` (its number in the history), `version` (one key) or `versions` (`{key: version}`), `keys` when the row names more (the change's other keys only had their metadata edited or were deleted), `deleted` (keys the same change deleted), `folders` (a change across folders) |
| `secret.deleted` | a change only deleted keys (a folder's delete too) | `via`, `change`, `version` or `versions` (the delete's), `folders` (a change across folders) |
| `secret.leaked` | a stored value turned up in a roll code repository (a change's added lines, a scan, or a push to its GitHub repository: "On GitHub.com: roll code's GitHub App") or in text reported published (`POST …/leaks` with `leaked: true`), or in a push a pre-receive hook let through with break glass, in the project holding the value, once a day for the same keys and place and whenever a rotation of them starts ("When a value leaks"); or GitHub's secret scanning found a placeholder (`secrets.placeholders.end`) | `repo` (and `project`, the repo's, when the value came from another's shared folder), `reported: true`, or `via: "breakglass"` with `pusher` and `refs` as the hook said them, `hook` (its token) (and `project`, the hook's, when it's another's), with `rotatable` (roll can rotate one of the keys), `rotating` (the keys `leaks.rotate = managed` rotates now; `false` with `reason: "rotated within the hour"` when the keys rotated for a leak within the hour, or `reason: "already rotated"` when a public certificate's renewal cap holds the leak's renewal, or `reason: "the reporter may not rotate it"` when a report's caller lacks the right `…/rotate` needs) and `requests` (the change requests opened for their rotation where approvals are needed), `revoking` (the serials of public certificates whose leaked key roll revokes at the CA first, `keyCompromise`); or `placeholder`, `consumer`, `reason` |
| `scan.finding` | `roll secrets scan` or roll MCP's credential guard (`POST …/leaks`), or a pre-receive hook (`POST …/scan`), matched values: a row per folder | `candidates`, `matched`, `guard`, and `breakglass` from a hook |
| `rotation.failed` | a managed key's scheduled rotation failed: once as a failing run starts (health's `rotation_failing` until one works); a leaked key's rotation failed | `reason`, `via: "leak"` (a leak's) |
| `rotation.succeeded` | a rotation worked, scheduled, `--now` or for a leak: a managed key's new credential (the row right after its `secret.changed` via `rotation`, in the same transaction), or a live link's resource credential reset | `mode` (`managed` or `live`), `scheduled`, `version` and `change` (managed), `sharing` (the keys holding the same credential by folder, when more than one; a reader sees only the folders it may read), `via: "leak"` and `grace_minutes: 0` (a leak's: the leaked credential revoked at once), `revoked: <serial>` (a public certificate's key moving off a certificate roll revoked at the CA) |
| `request.pending` | a change request or a secret request opened | `request`, `type` (`change` or `value`), `expires_at` (a secret request's) |
| `request.decided` | a change request approved or rejected (once its state moves) or closed; a secret request answered or cancelled | `request`, `type`, `state` |
| `sync.failed` | a sync's push failed | `sync`, `target`, `reason` |
| `decoy.used` | a decoy's credential was used (as often as its alert) | `decoy`, `route`, `ip` |
| `maker.unreachable` | whoever chose a reference, set up placeholders or made a sync can no longer reach it (once a day per maker and consumer) | `maker`, `consumer`, `reason` |
| `placeholder.echoed` | a host echoed a placeholder's value back | `placeholder`, `consumer`, `host` |
| `placeholder.wrong_consumer` | another consumer's proxy sent a placeholder | `placeholder`, `consumer`, `by`, `more_by`, `count` |
| `placeholder.wrong_host` | a placeholder went to hosts its key isn't bound to | `placeholder`, `consumer`, `hosts`, `more_hosts`, `count` |
| `production.unprotected` | `production` went from protected to not (health's `production_unprotected`) | |
| `access.changed` | an environment's protection or approvals changed (not its notify URL alone; `production.unprotected` instead when that's what it did), or a folder's change policy was set or removed | `what` (`environment` or `folder`), `protected` (an environment's), `approvals` (0: a folder's policy removed) |
| `env.deleted`, `env.recovered` | a standard environment was deleted (kept for its recovery window; ephemeral ones, previews', aren't events), or recovered within it | `purge_at` (deleted) |
| `project.deleted`, `project.recovered` | the workspace project was deleted (its recovery window starts), or recovered | `purge_at` (deleted) |

Rows that don't happen once (a leak found
on every check of the same change, a maker noticed on every use) are deduplicated through
`event_marks`, claimed in the row's own write, so two nodes never both write one.

### Tamper evidence

Audit rows sit in the same database as everything else, so someone who can write it could edit or
delete them. As CloudTrail's log file integrity validation does, each project's log is a hash chain
with signed digests, so such a change shows:

- **The chain.** Each row has a `seq` (1, 2, 3… per project) and `hash = sha256(previous hash,
  row)`, written in the row's own transaction. The row's bytes are a length-prefixed encoding of
  every field the API shows but `id` (`crates/roll-secrets-chain`, `canonical`), so they hash the same from SQLite,
  Postgres or an export. There are two forms, told apart by a label hashed first, so neither's bytes
  pass as the other's: v1, and v2 (v1's fields, then `as_operator`) for an admin account's rows
  alone. Rows written before v2, and every row since that isn't an admin's, hash as they always
  did; dropping the flag from a row or adding it changes its hash. An export with v2 rows (any
  admin account's row) verifies offline only with a `roll` built from #1511 (2026-11-30) on, every
  `cli-v*` release among them: one built before reads such a row as v1 and calls it `edited`. Since
  then `roll` refuses a row with a field it doesn't know ("the export is from a newer roll") rather
  than hash it without that field, so the next form says so instead of `edited`. The project's head (`audit_heads`) is updated in that transaction too:
  writers queue on the head's row lock (or SQLite's one writer), and a unique index on
  `(project_id, seq)` refuses a second row at one number anyway, so racing writers, on one node or
  several, never fork the chain.
- **Under load.** Every read of values writes a row, so 500 pods of a rollout reading one project
  take its head 500 times. Reads waiting on one node are group-committed: one of them writes
  everyone's rows (up to 256) onto the chain in one read-committed transaction, in the order they
  came, and the others answer once it commits. Batches from several nodes queue on the chain's
  claim (`code_sql::Conn::claim`, an advisory lock) rather than fail and re-run. A change writes its
  own row in its own serializable transaction, as before; when a batch commits under it, its next
  attempt holds the claim from before its snapshot, so reads can't starve it. Measured with
  `examples/bench concurrent` (Postgres 18 in Docker, `max_connections=500`, one project of 20
  keys, a writer changing a key every 20 ms; medians of 2 alternating runs on one node, 3 on eight,
  each pool its own; a shared 36-core host at load 35–50, so the numbers are low and noisy:
  base varied 2x run to run), reads a second and p99:

  | resolvers | before the chain | the chain alone (#281) | batched and claimed (now) |
  | --- | --- | --- | --- |
  | 1 node, 1 | 300, 6 ms | 236, 14 ms | 184, 20 ms |
  | 10 | 2,622, 28 ms | 420, 521 ms | 914, 77 ms |
  | 50 | 5,002, 42 ms | 704, 881 ms | 2,626, 52 ms |
  | 200 | 4,792, 103 ms | 468, 2.7 s (104 reads unaudited) | 3,029, 162 ms |
  | 500 | 4,436, 229 ms | 428, 4.4 s (515 unaudited) | 3,034, 332 ms |
  | 8 nodes, 10 | 1,493, 44 ms | 515, 345 ms | 590, 112 ms |
  | 50 | 1,999, 80 ms | 469, 1.5 s | 1,458, 93 ms |
  | 200 | 2,269, 198 ms | 181, 3.5 s (180 unaudited) | 1,994, 313 ms |
  | 500 | 2,419, 317 ms | 343, 3.5 s (706 unaudited) | 2,468, 514 ms |

  The chain alone re-ran each read's write up to 40 times (70,000 serialization retries in 10 s at
  500), gave up on some (the read answered, unaudited), and failed most changes made meanwhile: 3–5
  changes in 10 s, 2–3 of them failing, against 23–378 before the chain. Now no read goes
  unaudited and no change fails (52–300 in 10 s, each retried once: the only retries left). What's
  left is the chain itself: one batch at a time per project, each holding the claim for about three
  round trips and a commit. At 50 resolvers or more that's within 2x of before the chain on every
  line; few readers per node make small batches (eight nodes sharing ten readers: 0.4x).
- **The head's MAC.** The head carries an HMAC-SHA256 of `{project, seq, hash, start}` under a key
  derived from `ROLL_SECRET_KEY` (HKDF, its own label `audit:head:v1`), checked before every append
  and remade after it (two HMACs a write). Plain SHA-256 lets a database writer recompute every
  hash; the MAC means they can't move the head to match: not back over rows they cut from the end,
  not forward over rows they rewrote after the last digest, and not where the log starts. A head
  that fails the check is never MACed again or signed: it stays broken (`head`) until someone looks.
  After a deployment-key rotation the previous key's MACs still pass, and the hourly digests remake
  every head's with the current one.
- **Digests.** Every hour, the sweeper appends an `audit.digest` row (actor `roll:audit`) to each
  project's chain, moved or not. Its `digest` is a JWS (EdDSA, `typ` `roll-audit-digest`) signed
  with roll's digest key (below): `{project, seq, hash, last_at, at, start}`, the row before it and
  where the log starts. The digest is claimed per project in its own write, so two nodes don't sign
  one twice. Sinks get digests like any other row, so a SIEM or a locked bucket holds roll's
  signatures outside the database: recomputing every hash after an edit no longer matches what
  roll signed.
- **Gaps.** Before signing, the sweeper reads the newest digest the chain itself holds (with none,
  its first row). When that's over two hours old, or isn't the digest the head says roll last
  wrote, the rows after it can't be vouched for: a head put back from a copy passes its MAC, since
  nothing in the database can't be put back with it. The new digest then carries
  `gap: {after, since}` (that digest's seq, or 0, and its time), and `verify` reports the `gap` for
  as long as the digest is in the log, after any other break, so an old gap never hides a newer one.
  The head's own `digest_seq`/`digest_at` aren't MACed: they're only the sweeper's schedule, and a
  MAC over them would pass on a copy too. A signer stopped for over two hours (every node down)
  shows as a gap the same way: roll can't tell the two apart.
- **Verifying.** `GET …/audit/verify?since=` (`read`) walks the chain from its start, or from the
  last digest before `since`, and answers `AuditVerification`: the rows walked (`from`–`head`), how
  far a valid digest vouches for them (`through`, `signed_at`), and the first thing that doesn't
  hold (`broken: {seq, reason, detail}`): `edited` (a row doesn't match its hash), `missing` (a
  gap), `rewritten` (the chain isn't what a digest signed), `signature` (a digest no key of roll's
  signed, or an issuer key's after the chain's first digest-key digest), `pulled` (a digest on a
  pulled key that no later good digest covers: below), `truncated` (rows gone from the end; the
  head still counts them), `cut` (rows gone from
  the start other than by retention), `unchained` (a row added outside the chain), `head` (the
  head doesn't carry roll's MAC), `stale` (the newest digest is over two hours old: the signer
  stopped, or rows after it were cut and the head put back from a copy) or `gap` (a digest roll
  signed after such a span). The dashboard's audit log
  shows "Verified through #N" or the break. `roll secrets audit verify [--since TIME]` asks the
  same. Two more fields say what the digests rest on: `legacy: {signer: "issuer key", digests,
  through}` (digests from before the digest key, which count) and `pulled: [{kid, pulled_at,
  digests, first, last, countersigned}]` (digests on pulled keys, which don't); both are left out
  when there are none.
- **The digest key.** Digests have a key of their own, as CloudTrail's digest files do, never
  roll's issuer key (which clouds and apps' tokens trust): a leak of either forges nothing the other
  signs. Ed25519 (JWS `EdDSA`): only roll's code checks a digest (the server and `audit verify`),
  so nothing needs RS256 as Azure does; the keys are small and quick to make, signatures are
  deterministic, and a digest key can't pass for an issuer key or the other way round (each kind is
  checked with its own algorithm only). A row in `audit_keys` holds the private key sealed under a
  data key of its own (sealed with `ROLL_SECRET_KEY`), with its kid and its `legacy` list as
  associated data, and is roll's only when that opens and is the private half of the row's `x`.
  Health's `resealed` counts digest keys after a deployment-key rotation, as it does projects'.
  Its public halves are `GET /v1/secrets/audit/jwks` (public: `keys`, every digest key but pulled
  ones, retired included, as their digests stay in the log; `legacy`, the issuer keys whose digests
  still count; `pulled: [{kid, pulled_at}]`). It's made at startup, before the issuer's key.
- **Its rotation.** Every 90 days (`ROLL_SECRETS_AUDIT_KEY_ROTATE_DAYS`, at least 1) the sweeper
  makes a new key that signs at once (nothing caches the digest JWKS the way clouds cache the
  issuer's), and the old one retires: it signs no more and stays published. `POST
  /v1/secrets/audit/key/rotate` (`roll secrets audit key rotate`; the operator's) rotates now.
  Save the digest JWKS again after any rotation.
- **Pulled digest keys.** For a key that may have leaked, `{"now": true, "retire": "<kid>"}`
  (`roll secrets audit key rotate --now --retire KID`; the operator's, both or neither; a kid that
  isn't one of roll's, or was pulled already, is a 404) makes a new key that signs at once and pulls
  `<kid>` in the same write: its private half is wiped (so no database edit makes it roll's again)
  and it moves to the JWKS's `pulled`. Every project's head is made due, and the rotation signs
  every chain under the new key before it answers (`{kid, pulled, signed}`). Each is an
  `audit.key.rotate` row (actor `operator`, or an admin account's person with `as_operator`) in
  every project's log, either kind of rotation. Then:
  a digest on a pulled key never vouches for anything itself, whatever time it claims (an attacker
  chooses that too). It's reported in `pulled`; the chain walks through it, and the next digest
  under a good key covers it (its hash runs through every row before it, and roll signs it only
  over a head carrying its MAC), which is `countersigned`. One no later good digest covers is a
  `pulled` break: the log from there on needs the next good digest, or a sink's copy, to be
  trusted. An export taken before the rotation is such a log: export it again.
- **What a leaked digest key can do.** Sign any digest, for any project, rows and start. Against
  the server, nothing more: rows it rewrote change the chain's last hash, and the head that would
  have to match carries a MAC under `ROLL_SECRET_KEY`, so `verify` says `rewritten` or `head`
  whatever digests it signs. Against an export checked offline (no head, no MAC), it can forge a
  whole log that verifies, until it's pulled; after, every digest it signed is refused unless a
  digest under a later key covers it, which only roll can sign. It forges no cloud's or app's
  token, and pulling it touches no cloud trust. A saved digest JWKS from before the pull still
  trusts the key: save it again after an emergency.
- **Legacy digests.** Digests an older roll signed with its issuer key (RS256) keep verifying,
  marked `legacy: issuer key`, against the issuer keys in the digest JWKS's `legacy` (or an issuer
  JWKS saved before the upgrade: `--jwks` again), and only before the chain's first digest under
  the digest key: from the first hour after the upgrade, new digests use the digest key, and the
  issuer key never signs one again. A pulled issuer key's legacy digests are treated as a pulled
  digest key's.
- **Whose keys.** A row in `oidc_keys` or `audit_keys` is roll's only when its sealed private key
  opens with the deployment key and is the private half of the row's public key. Only those sign,
  check digests and are published (the issuer's in its JWKS, which GCP, Azure and AWS trust too).
  A row that fails is logged by kid (never the key) and ignored, so a database writer who adds a key
  of their own gets neither a digest nor a cloud to accept their signature.
- **Offline.** `roll secrets audit verify -p prj_… --file audit.jsonl --jwks keys.json` checks an
  export (`audit --format jsonl`, unfiltered: a filtered one has gaps, and so has a token's where a
  decoy's rows were, see Decoys, and anyone's but the operator token's where another person wrote
  a personal value, see "Audit log") on the machine it runs on.
  `--jwks` is required: the digest JWKS as saved earlier from `/v1/secrets/audit/jwks` and kept
  apart from roll, since keys fetched from the server being checked would vouch for themselves.
  Save it once, and again after each rotation of the digest key (an emergency's names the pulled
  key). It carries the legacy issuer keys too; an issuer JWKS saved before the upgrade can be given
  as a second `--jwks` (its keys count only where the digest JWKS names them). A file whose digests
  name another project than `-p`, or more than one, is refused (a `prj_…` id needs no server; a
  name is looked up), and so is a row with a field this `roll` doesn't know: a newer roll's export,
  which an older one can't hash ("The chain" above). An export of the newest 10,000 rows starts
  checking at its first digest, and a row without a `seq` after the chain began is `unchained`.
  Staleness isn't checked offline: an export is a copy from some time. Rows after the last signed
  digest are chained but signed by nothing yet, so whoever holds the file could rewrite them and
  their hashes: they're named (`rows #N–#M aren't signed by a digest yet`, `unsigned: {from, to}`
  with `--json`) and fail the check unless `--allow-unsigned-tail`; compare them with a sink's
  copy.
- **Retention** cuts the chain only at a digest at least 400 days old, which is then where the log
  starts: a signed anchor, its hash the one before it. The digest written in the cut's own
  transaction signs the new start, so rows removed from the start any other way are a `cut`.
- **Older rows** written before the chain have no `seq` or hash: they count as `unchained`, the
  chain starts at the first row after them, and they're dropped by age as before. A row written by
  a node still running an older roll during an upgrade shows as `unchained` too.
- **A deleted log**: every project's head is made, MACed, with the project (one from before has
  its head made once, at the first start with the deployment key). Rows and head deleted together
  don't read as a new log: `verify` reports `head` for a project with changes or chained rows and
  no head, and roll writes nothing to it (a write there fails with 500).
- **What it can't show without a sink**: someone holding both the database and `ROLL_SECRET_KEY`
  can rewrite anything and sign it again, MAC and digests alike. Someone who can write only the
  database can put back a copy of its rows and head from earlier: once that copy's newest digest is
  over two hours old, roll's next digest records the gap for good, but rows written in the two hours
  after it (digests included) can be cut and the copy put back before then, and roll signs on
  without a trace in the database. Only a copy held outside it catches that: a sink (a SIEM, a
  locked bucket) that already received the digests the copy lacks, or a saved `--jwks` file for a
  key roll never made. Someone holding a digest key but not `ROLL_SECRET_KEY` is above ("What a
  leaked digest key can do").


## HTTP API

Bodies are JSON and every error is `{"error": string, "code"?: string}`. A signed-in session that
hasn't confirmed it's them lately gets 403 `step_up_required` from any route below that reveals,
backs up, bypasses, purges or deletes where an environment asks for it ("Step-up"), and a person
whose reveal waits on an approval gets 403 `reveal_approval_required` from any route below that
reveals there, and 403 `lasting_approval_required` (with `lasting`, the registration to ask for)
from one that registers lasting access there ("Approved reveals"). Paths below are under
`/v1/secrets/projects/{project}`. `{env}` is an environment slug, `{key}` a secret key, and the folder
is the `path` query parameter (default `/`). `{project}` is a workspace project id; a project that
isn't in the workspace is 404.

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/secrets/health` | | `{ok, error?, fips, key: "env"\|"kms"\|"gcp-kms"\|"azure-kv"\|"vault-transit"\|"pkcs11"\|"file"\|"shares"\|"missing", resealed: "all"\|number\|null, customer_managed, rekeying, rekey_stuck: {project, why, retry_at}[], issuer_pulled: {kid, pulled_at, detail}[], links: string[], syncs: string[]}` (`links`, `syncs`: the kinds registered; `rekeying`: projects still re-encrypting after a data key rotation; `rekey_stuck`: those whose last turn got nowhere, waiting to be tried again ("Taking turns"); `issuer_pulled`: issuer keys an emergency rotation pulled in the last 30 days; `error`: why a wrong deployment key serves nothing, when it is one, and every route then answers 503 `wrong_key`; `region.spool`, in several regions: each read region's spool and whether it's drained, `resealed` being `"all"` only once every one is ("In several regions")) |
| `GET`, `POST /v1/secrets/unseal` | `{share}` (`POST`) | `{sealed, have?, need?, error?}`: a sealed node's progress (public; see "Starting sealed"); 429 with `Retry-After` past the limits |
| `GET` | | `{project, environments: Environment[], previews: number, history_days: number \| null, validity_checks: "on" \| "off", leaks: {rotate: "managed" \| "off"}, breakglass: string[], deletion: {window_days, holds: string \| null}}` (`deletion`: what deleting the workspace project takes with it, as its refusal says it, and how many days it stays recoverable; `leaks.rotate`: "When a value leaks") |
| `PATCH` | `{history_days?, validity_checks?: "on" \| "off", leaks?: {rotate: "managed" \| "off"}, breakglass?: string[]}` (`breakglass`: who may push past a pre-receive hook, at most 100 of a pusher's login through one hook's token, `alice@token:<id>` (taken once that token's hook has named a pusher), a bare `alice` (bound to the one scan-only token whose hook has named alice; 400 when none has, or several have), `token:<id>` and `*`; `[]` no one; a list that lets anyone past is a standing admin's signed-in session or the operator's (an elevation 403, any other token or a call through roll's MCP server 403 `needs_session`), `[]` any admin's; the answer is the list as stored, and `breakglass_hooks: {"token:<id>": name}`, each bound scan-only token's name as roll-access has it now) | what changed, as given (`admin`; validity checks audited as `validity.checks`, leak rotation as `leaks.rotate`, break glass as `scan.breakglass`) |
| `GET /grid?path=` | | `Grid` |
| `GET /environments` | | `Environment[]` in order |
| `POST /environments` | `NewEnvironment` | 201 `Environment` |
| `DELETE /environments?label=k=v` | | `{deleted: string[]}` (ephemeral only) |
| `PUT /environments/order` | `{order: slug[]}` | `Environment[]` |
| `GET /environments/{env}` | | `Environment` |
| `PUT /environments/{env}` | `Ensure` | 201 or 200 `{environment, created, change}` (409 `mismatch`; `branches` on a standard environment is a 400, an addition by anyone but roll previews or the operator a 403) |
| `PATCH /environments/{env}?confirm=` | `{slug?, name?, expires_at?, max_age_days?}` | `Environment` (`slug`: a standing admin's of both slugs, from their signed-in session or the operator: an elevation 403, any other token or a call through roll's MCP server 403 `needs_session`; 409 `confirm_required` while a role, token or identity names either slug, unless `confirm` is the new slug) |
| `DELETE /environments/{env}?confirm=` | | 204 for an ephemeral one; 200 `{environment, deleted_at, purge_at}` for a standard one, kept for the window; 202 `{request}` when its policy asks for approvals (409 `confirm_required`, naming what breaks, until `confirm` repeats the slug of a protected or referenced one) |
| `GET /environments/{env}/deletion` | | `{environment, secrets, window_days, confirm, needs_request, approvals, breaks: {project?, environment, path, key?, via: "reference" \| "import" \| "service" \| "sandbox" \| "sync" \| "identity" \| "token", name?, id?}[]}` (`delete`; `name`: the service, sandbox, identity or token's, or a sync's `kind target`; an identity's or token's `name` and `id` only for a project admin) |
| `POST /environments/{env}/recover` | | `{project, environment, recovered_at, rotated, rotation_failed: string[]}`: a deleted environment back within its window (`admin`; audited as `environment.recover`) |
| `PUT /environments/{env}/policy` | `{protected, approvals?, approvers?, notify_url?, approval_ttl_days?, bypass?, step_up?, reveal_approval?}` | `Environment` (`approval_ttl_days` 1–30; `bypass` people, `group:<id>` or `role:X`, at most 50. Both kept when absent, as `notify_url` is; `null` resets them: 7 days, the standing admins. `step_up` ("Step-up"): kept when absent, only with `protected` (400 otherwise; unprotecting ends it), 403 naming the policy when it's off under `step_up_protected`; turning it off or unprotecting where it's asked is 403 `step_up_required` for a stale session. `reveal_approval` ("Approved reveals"): kept when absent, only with `protected` (400 otherwise; unprotecting ends it); turning it off asks a recent sign-in as step-up's off does. A standing admin's signed-in session or the operator; any other token, or a call through roll's MCP server, 403 `needs_session`) |
| `GET /environments/{env}/folder-policies` | | `FolderPolicy[]` |
| `PUT /environments/{env}/folder-policies?path=` | `{approvals?, approvers?, approval_ttl_days?}` | `FolderPolicy` (`admin`: a standing admin's signed-in session or the operator, any other token or a call through roll's MCP server 403 `needs_session`; `approval_ttl_days` 1–30, kept when absent, 7 for a new policy) |
| `DELETE /environments/{env}/folder-policies?path=` | | 204; 404 when the folder has none (`admin`, as `PUT`) |
| `GET /environments/{env}/folders?path=` | | `{path, folders: Folder[], can: Action[], can_environment: Action[], can_project: Action[]}` (`can`: of `read`, `reveal`, `write`, `delete` and `admin`, what the caller may do in the folder, or be asked for at the gate (`ask`); a rule limited to some keys counts. `can_environment` and `can_project` the same over the whole environment (a rollback's `write` and `reveal`) and the whole project (a decoy's and "who can read it"'s `admin`), so a caller with rights on a folder alone isn't offered those. The dashboard offers only these; every request is still decided on its own) |
| `POST /environments/{env}/folders` | `{path}` | 201 `Folder` |
| `DELETE /environments/{env}/folders?path=&retire_now=` | | `{change: Change \| null}` (`retire_now=true`: every key's, as a delete's; other people's personal values under it go too, but `keys` counts only shared keys and the caller's own, and `change` is `null` when it deleted only others', as the change view shows it) |
| `GET /environments/{env}/imports?path=` | | `Import[]` |
| `PUT /environments/{env}/imports?path=` | `Import[]` | `Import[]` (`write` here, `reveal` at each source; on a protected environment or a folder under a change policy, a standing admin's signed-in session or the operator: 403 for an elevation, 403 `needs_session` for a token or a call through roll MCP; bound to who set them) |
| `GET /environments/{env}/exports?path=` | | `Export[]` |
| `POST /backup` | `{recipient}` | `{sealed, context, warnings}`: the whole project, sealed to `recipient` (admin and reveal over the whole project: `admin` alone is a 403; archive version 2, at most 48 MiB before sealing, else 409 `limit`; a token's carries registrations and encryption keys by name only and syncs without their credentials, `warnings` naming them) |
| `POST /backup/verify` | `Archive` (an opened backup; a body up to 65 MiB) | `{project, at, v, environments, keys, registrations, identities, syncs, refused, names, settings, left_out, live_keys}` (admin and reveal over the whole project; nothing written; 10 a minute for anyone but the operator, then 429): each part `{archive, live, missing, extra, changed, counts}`, by name; a token's has `names: false`, counts only and no `refused` |
| `GET /backup/latest` | | `{sealed, context, key}`: the schedule's newest backup, still sealed (admin; 404 with no schedule or none landed yet) |
| `GET /backup/schedule` | | `BackupSchedule` or null (admin): bucket, recipient, `every_hours`, `keep`, `next_at`, `last_at`, `last_key`, `last_error`, `created_by`, `registrations`, `paused_at`, `paused_why` |
| `PUT /backup/schedule` | `{bucket, recipient, every_hours?, keep?}` | `BackupSchedule` (admin and reveal over the whole project; one of the project's roll buckets; the first backup at once; lifts a cut-off's pause) |
| `DELETE /backup/schedule` | | 204 (admin; the backups made stay) |
| `POST /restore` | `Archive` (an opened backup, version 1 or 2; a body up to 65 MiB) | `{environments, secrets, registrations, identities, syncs, resumed, warnings}` (admin; an archive with protection, folder policies or `breakglass` a standing admin's signed-in session or the operator: an elevation 403, any other token or a call through roll's MCP server 403 `needs_session`; an empty project, or one a restore of the same backup stopped part-way in, which it finishes: `resumed`; identities disabled and syncs paused until an admin resumes them) |
| `GET /suggestions` | | `Suggestion[]`: canvas resources linked nowhere yet, with their usual keys and where they'd go |
| `GET /shared` | | `Import[]`: the folders other projects share with this one |
| `PUT /environments/{env}/exports?path=` | `{project}[]` | `Export[]` (admin) |
| `GET /environments/{env}/secrets?path=` | | `Secret[]` (own, imported, inherited; no values); a key the caller overrides answers twice, the shared row (`overridden: true`) just before their personal one |
| `GET /environments/{env}/secrets/{key}?path=&type=` | | `Secret` |
| `PUT /environments/{env}/secrets/{key}?path=` | `SetSecret` | `Written`; 409 `stale` when `if_version` isn't the key's version; without `value` (or `link`) it only changes a key already at that path and type, else a 400 "a new secret needs a value" (`""` is a value; a batch's sets too) |
| `DELETE /environments/{env}/secrets/{key}?path=&type=&if_version=&retire_now=` | | `Written`; 409 `stale` when `if_version` isn't the key's version; `retire_now=true`: a managed key's credential ends now, not after its grace ("A deleted key's credential") |
| `GET /environments/{env}/secrets/{key}/value?path=&resolve=` | | `{value, problems}` |
| `POST /environments/{env}/decoys` | `NewDecoy` | 201 `Secret` (admin, signed in or the operator; 403 for any token; a new key, never its value; 409 `exists` when the key is there; "Decoys") |
| `GET /environments/{env}/secrets/{key}/totp?path=` | | `{code, expires_at, period}` (`reveal`; a key that isn't a TOTP key is a 400; audited as `secrets.totp`, without the code) |
| `POST /environments/{env}/secrets/{key}/totp/verify?path=` | `{code}` | `{valid}` (`write` on the key, and where its seed is set when another project shares it; 6–8 digits or a 400; each code accepted once; five wrong ones in 15 minutes are a 429 `rate_limited` until the window ends; audited as `secrets.totp_verify`, without the code) |
| `GET /environments/{env}/secrets/{key}/versions?path=&type=` | | `Version[]` newest first |
| `GET /environments/{env}/secrets/{key}/versions/{v}/value?path=&type=` | | `{value}` |
| `POST /environments/{env}/secrets/{key}/rotate?path=` | | `Applied` |
| `POST /environments/{env}/secrets/{key}/purge?path=` | `{before_version?}` | `{purged}` (`admin`) |
| `PUT /environments/{env}/secrets/{key}/hosts?path=` | `Hosts` | `Hosts` (`admin`; a shared key of the folder itself, not a dynamic link's; see "Using a key without seeing it") |
| `DELETE /environments/{env}/secrets/{key}/hosts?path=` | | 204 (`admin`); 404 when it isn't bound |
| `GET /environments/{env}/values?path=&format=&resolve=&dynamic=&strict=&digest=&codes=&name=&namespace=&seq=&at=` | | `Values` (`codes=1`: `<KEY>_CODE` beside each TOTP key, never a 304; `dynamic=false`: a dynamic key is left out, named in `dynamic`, instead of a fresh credential; `strict=1`: any problem is a 409 `unresolved` naming the keys, so a reader keeps what it had; `digest=1`: the folder's `…/digest`, taken just before the read, as `digest`; with `seq`: as stored after that change, `seq` in the answer), or text with `format`: `dotenv`, `shell`, `json`, `yaml`, `docker` (`--env-file`; a value with a line break is a 400 naming the key) or `kubernetes` (a Secret named `name`, default the environment, in `namespace`); with `digest=1` or `If-None-Match` an `ETag` (the digest), and `If-None-Match` with the digest still current is a 304 that decrypts and issues nothing, and writes one `secrets.revalidate` row a day per caller and folder (so health and insights still see the folder read) (never for a folder holding a dynamic credential unless `dynamic=false`: a lease ends without moving the digest) |
| `POST /environments/{env}/values/delta?path=&dynamic=` | `{digest?, basis?, stamps?: {KEY: stamp}}` (what the watcher holds; `{}` for none; at most 4 MiB, else a 413) | `ValuesDelta` (`reveal`, as `…/values`; see "Delta reads"): `delta: true` with only the keys whose stamp differs from the one held (and every live link's, read again), the names held that the folder no longer answers in `removed`, the changed keys' `stamps`, and every list as the whole folder's; or `delta: false`, the full set as `…/values?digest=1` answers it with every key's stamp, whenever the delta can't be proven exact (nothing held, another `basis`, a dynamic credential a read would issue, stamps that couldn't be worked out). Audited as `secrets.export` naming the keys returned; nothing changed is a `secrets.revalidate` row a day, as a 304. A held key or stamp of the wrong shape is a 400 |
| `GET /environments/{env}/insights?path=` | | `Insights` (read) |
| `GET /environments/{env}/reach?path=&key=` | | `Reach` (a project admin's): tokens and identities that reach it, syncs, live leases and attributed shares, projects it's shared with, folders that import it, readers in 30 days, `frozen` |
| `POST /environments/{env}/reach/cut-off?path=&key=` | `{why, tokens?, identities?, leases?, placeholders?, shares?, syncs?, backups?, freeze?}` | `CutOff`: what was cut, what was left to the operator (`skipped`: tokens reaching beyond the project) and what failed, with why (a project admin's; idempotent) |
| `DELETE /environments/{env}/reach/cut-off?path=` | | 204: the folder's freeze lifted (a project admin's by their standing role, never an elevation's: 403; 404 when it isn't frozen) |
| `GET /environments/{env}/digest?path=&since=&wait=` | | `{digest}` (read: changes when the values would; a rule limited to some keys gets the digest of those keys alone, which no other key's write moves; a live link counts its value's keyed fingerprint as the product answers, read at most every 10 s, and at once when roll rotates it or the product's own password, reset or restore route changes it). With `since` (a digest the caller has) and `wait` (seconds, at most 25), a long poll: it answers as soon as the digest differs, else with the same one when `wait` runs out (at most 32 held per caller, an admin's session counting as its person and not as the one `operator`, and each login of a workload identity on its own; at most 512 per workload identity, so a fleet on one identity still holds its polls; and 4096 per node; past that it answers at once); `roll run --watch`, `roll secrets render --watch` and every runtime client's watch (TypeScript, Go, Python, Java, .NET and Ruby) use it (and roll apps' redeploys in process, through `SecretSource::wait_digest`: one held poll per environment), so a change to the project's own values reaches them in a second or two (a live link's product-side change, or another project's shared folder, within about 10 s) |
| `POST /environments/{env}/resolve` | `{path?, consumer, seal_to?, seal_version?, untrusted?, dynamic?, codes?, placeholders?, placeholder_minutes?, maker?}` | `Values` or `{sealed, context, problems, leases, lease_ends, dynamic, linked, followed, placeholders}` (`placeholders: true`: each key bound to hosts is an `rlph_…` placeholder in `values`, named in `placeholders`, for 1 to 43,200 minutes (default 1,440); refused for a workload identity's login; `maker`: who made the consumer, who must reveal here; not a sensitive key's for a reader that couldn't read it unless its binding has `untrusted`; not a key holding a reference, which is left out as a problem; `dynamic: false`: a consumer that can't renew leases, such as a preview's service, gets no dynamic credential; those keys are left out, named in `dynamic`; a key linked to a resource the ephemeral environment branched is left out and named in `followed`, in the clear beside a sealed box: names only) |
| `GET /environments/{env}/changes?before=&limit=` | | `Change[]` newest first (without the changes that only wrote another person's personal values; `keys` never counts those) |
| `POST /environments/{env}/changes` | `Batch` | 201 `Applied` |
| `POST /environments/{env}/diff` | `{dotenv} \| {json}, path?` | `{added, changed, same, missing, references, linked}`: a local copy against the folder by fingerprint, names only (`reveal`, audited) |
| `POST /environments/{env}/import` | `{dotenv \| json, path?, overwrite?, replace?, message?, request?, if_seq?}` (`json`'s array items may say `sensitive: true`: the key gets the tag; `replace` never deletes a key the caller can't reveal, nor sets one to an empty value: it's named in `kept`, and in a warning) | 201 `Applied & {skipped, kept}` or `{request, skipped, kept}` |
| `GET /environments/{env}/changes/{seq}?state=` | | `ChangeDetail` (a personal value's item only for its owner; 404 for a change that only wrote another person's; fingerprints only where the caller may reveal the key: `null` in an item, `""` in `state`) |
| `POST /environments/{env}/rollback` | `{to?: seq, at?: ms, message?, bypass?, reason?}` (`reason` required with `bypass`, audited; `bypass` is a standing admin's from their signed-in session or the operator: an elevation 403, any other token or a call through roll's MCP server 403 `needs_session`) | 201 `Applied` (shared keys and the caller's own personal values) |
| `GET /compare?from=&to=&path=` | | `Compare` |
| `POST /environments/{env}/promote?from=` | `{path?, keys?, message?, dry_run?, expect?}` | 201 `Applied`; with `dry_run`, 200 `PromotePlan` and nothing written; with `expect` (each reviewed key's `source_stamp`, by key), 409 `stale` (naming the keys) when the source or the target moved since the plan |
| `GET /environments/{env}/requests?state=&limit=&before=` | | `Request[]`, newest first (200 at most); with `limit` (1-200) or `before`: `{requests: Request[], next?}`, `next` the next page's `before` while more may follow (`state` filters in SQL, one of `Request.state`'s or a 400, folder reach after it: a page is read again, 10 times at most, until it's full) |
| `POST /environments/{env}/requests` | `Batch` | 201 `Request` of the shared ops (the caller's `type: "personal"` ops are written with it, needing no approval; 400 when there are no others) |
| `GET /environments/{env}/requests/{id}` | | `Request` |
| `GET /environments/{env}/requests/{id}/values?key=&path=` | | `RequestValue[]` (`reveal`; audited: the value now and the one proposed; `key`: that item alone, 404 when the request doesn't change it; 409 once it's applied, closed or stale, when it carries no value) |
| `POST /environments/{env}/requests/{id}/review` | `{verdict: "approve"\|"reject", comment?}` | `Request` |
| `POST /environments/{env}/requests/{id}/apply` | `{bypass?, reason?}` (`reason` required with `bypass`, audited; `bypass` as rollback's) | `Request` |
| `POST /environments/{env}/requests/{id}/close` | | `Request` |
| `POST /environments/{env}/requests/{id}/reopen` | | `Request` (its author, or a standing admin from their signed-in session or the operator: 403 for an elevation, 403 `needs_session` for a token or a call through roll MCP; 409 unless it's `rejected`: every review dropped, `open`, its approvers mailed again) |
| `GET /environments/{env}/reveal-requests?state=` | | `RevealRequest[]`, newest first (200 at most): the caller's own, and those of folders they're an admin of on their standing role (`state`: `open`, `approved`, `denied`, `used` or `expired`) ("Approved reveals") |
| `GET /environments/{env}/lasting-access` | | `LastingAccess[]`: what reads the environment later as a person, made-before-the-protection first, then newest first (at most 500 of each kind); its standing admins and the operator, 404 for anyone else ("Reviewing lasting access") |
| `POST /environments/{env}/reveal-requests` | `{kind?, path?, keys?, lasting?, reason}` | 201 `RevealRequest` (a person's session or token: 400 for any other caller, and where the environment doesn't ask; 403 for what the caller may not reveal; 429 with 10 waiting; `kind` `look` (default: `path`, `keys` 1–100, absent for every key in the folder and under it) or `lasting` (`lasting` as a `lasting_approval_required` answer gave it, in this environment; no `path` or `keys`); `reason` 1–500 characters; its approvers mailed) |
| `GET /environments/{env}/reveal-requests/{id}` | | `RevealRequest` (its person, or an admin of its folder; 404 to anyone else) |
| `POST /environments/{env}/reveal-requests/{id}/approve` | `{note?}` | `RevealRequest` (an approver of the environment's changes who's an admin of its folder on their standing role, from their signed-in session or the operator: 403 `needs_session` for a token or a call through roll MCP, 403 for its own person; 409 unless it's `open`) |
| `POST /environments/{env}/reveal-requests/{id}/deny` | `{note?}` | `RevealRequest` (as `…/approve`) |
| `GET /links` | | `LinkTarget[]` |
| `GET /leases` | | `Lease[]` |
| `DELETE /leases/{id}` | | 204 (whoever may delete there, or the person it was issued to, from any of their sessions and tokens, while they may still reveal there; 403 for another's) |
| `POST /leases/{id}/renew` | `{ttl_minutes?}` | `Lease` (as ending one: `delete` there, or the caller it was issued to with `reveal`) |
| `GET /placeholders` | | `PlaceholderRecord[]`, newest first, where the caller may read (never the placeholder) |
| `DELETE /placeholders?consumer=` | | `{ended}`: the consumer's live placeholders the caller may `delete` |
| `DELETE /placeholders/{id}` | | 204 (`delete` in its folder); 409 when it's already ended |
| `GET /identities` | | `Identity[]` (admin) |
| `POST /identities` | `NewIdentity` | 201 `Identity` |
| `DELETE /identities/{id}` | | 204 (its tokens, and a machine identity's machines, revoked) |
| `PATCH /identities/{id}` | `{disabled}` | `Identity` (admin; a person's): `false` enables one a cut-off disabled, `true` disables it and revokes its live logins |
| `PUT /identities/{id}/jwks` | `{jwks}` | `Identity` (admin; a person's): its pinned keys replaced, its id kept (400 for an `aws` or `machine` one) |
| `POST /identities/{id}/bootstrap` | `{minutes?, allowed_ips?, credential_hours?}` | 201 `{identity, chain, secret, expires_at}` (admin; a person's; a `machine` identity's single-use `rlbt_…`, "On a VM") |
| `GET /identities/{id}/machines` | | `MachineChain[]` newest first (admin): `{chain, state, credential_hours, created_at, created_by, refreshed_at, expires_at, revoked_at, revoked_why}`, `state` `waiting` (its bootstrap token not exchanged yet), `live`, `ended` or `revoked`; never a secret |
| `DELETE /identities/{id}/machines/{chain}` | | 204 (admin, audited as `identity.machine.revoke`): the machine's credential and its logins' tokens revoked at once; it needs a new bootstrap token |
| `POST /identities/{id}/machines/prune` | | `{pruned}` (admin, audited as `identity.machine.prune` when any): forgets the machines whose last credential has ended, revoked or not; one still within its credential's life stays (it holds its place in the 1,000) |
| `POST /v1/secrets/login` | `{identity, token}`, `{identity, aws: {method, url, headers, body}}` or `{identity, machine}` | `{token, expires_at, project, identity}` (public; `aws`: a signed `GetCallerIdentity`, "AWS IAM"; `machine`: a machine credential) |
| `POST /v1/secrets/login/bootstrap` | `{identity, token}` | `{identity, chain, secret, expires_at, refresh_at}` (public: a bootstrap token for a machine credential, `rlmc_…`; 401 for one used already, which revokes its machine) |
| `POST /v1/secrets/login/refresh` | `{identity, credential}` | as `…/login/bootstrap` (public: the current machine credential for the next; the one presented is spent) |
| `GET /audit?env=&key=&actor=&action=&before=&since=&limit=&digests=&format=` | | `AuditEntry[]` newest first, or CSV/JSONL with `format`; `digests=false` leaves out `audit.digest` rows; without the rows of other people's personal writes, except for the operator token |
| `GET /events?after=&limit=&kinds=&environment=&latest=` | | `{events: SecretsEvent[], next}` in commit order after the cursor (`limit` 1–500, default 100; `kinds` comma-separated, a family as `request.*` (`secret.*` is `secret.changed`, `secret.deleted` and `secret.leaked`), 400 for an unknown one; `environment` needs read there); `latest=1` answers `{events: [], next}` at the head, 400 with `after` ("Events") |
| `GET /required` | | `Required[]` |
| `PUT /required` | `Required[]` | `Required[]` (replaces the list; `admin`) |
| `GET /shares` | | `Share[]` newest first |
| `POST /shares` | `{ciphertext, note?, views?, ttl_minutes?, from?: {environment, path?, key}}` | 201 `Share` (`from`: the key the value came from, `reveal` there) |
| `DELETE /shares/{id}` | | 204 (whoever made it, from any of their sessions and tokens, or an admin; 403 for another's) |
| `GET /syncs` | | `{syncs: Sync[], kinds: SyncKind[]}` |
| `POST /syncs` | `NewSync` | 201 `Sync & {signing_secret?}` (shown once; `admin`) |
| `POST /syncs/preview` | `NewSync` | `{names, credentials, missing_credentials, unknown_keys}`: what it would push, before it exists (`admin`; names only, the platform isn't called) |
| `DELETE /syncs/{id}` | `?remove=true` (certificate kinds) | 204 (`admin`). With `remove=true` the certificate it pushed is deleted at the target first: 409 `in_use` when ACM refuses one in use, 502 for another failure (both keep the sync, with the error); 400 for a kind that pushes values |
| `PATCH /syncs/{id}` | `{paused}` | `Sync`: pause or resume, with what running the kind needs (`admin`; `reveal` for a product's kind) or `admin`. Resuming one roll or a cut-off paused (`paused_why`) is `admin` only; resuming pins its credentials' versions as they are; it's due at once |
| `PUT /syncs/{id}` | `{target, keys?, prefix?, template?, keep_removed?}` | `Sync`: its definition edited under its id, checked as `POST /syncs` checks one (`admin`, and `reveal` for a kind that pushes values; 400 for a product's kind; 409 `running` while a push holds it); the editor becomes its maker; due at once ("Editing") |
| `POST /syncs/{id}/run` | | 202 `Sync` with `queued: true`: a push of every key, made by the next pass (`admin`; 409 `paused`) |
| `GET /v1/secrets/shares/{id}` (public) | | `{note, views_left, expires_at}` |
| `POST /v1/secrets/shares/{id}/open` (public) | | `{ciphertext}` (one open used) |
| `POST /environments/{env}/value-requests?path=` | `NewValueRequest` | 201 `ValueRequest` with its `token` (`rlq_…`, only here) and `link` (`write` on the folder) |
| `GET /value-requests` | | `ValueRequest[]` newest first (never a key or a token) |
| `DELETE /value-requests/{id}` | | 204 (whoever asked, from any of their sessions and tokens, or an admin of the folder) |
| `GET /v1/secrets/value-requests/{token}` (public) | | `{id, note, keys, expires_at, public_key, asked_by, project}` (who asked and the project, as roll knows them now); 404 for anything but a live token; 410 `gone` once answered, expired or cancelled, or once whoever asked can't write there (which closes it) |
| `POST /v1/secrets/value-requests/{token}/answer` (public) | `{values: Record<string, Sealed>}` | 204; 410 `gone`; 429 past 5 a minute per request or 10 per address |
| `GET /audit/verify?since=` | | `AuditVerification`: the chain walked from its start (or the last digest before `since`) and the first break; `legacy` (digests the issuer key signed before the digest key) and `pulled` (digests on pulled keys, and the good digest covering each) when there are any |
| `GET /notifications` | | `Notification[]`: the caller's own; an admin of the project, every one in it ("Being told") |
| `POST /notifications` | `{kinds?, environment?, channel}` (`kinds` as `/events` takes them, none for every kind; `channel` `{slack: {install, channel}}`, `{discord: {install, channel}}` or `{email: "own"}`) | 201 `Notification` (`{id, project, user, kinds, environment?, channel, state, error?, error_at?, delivered, delivered_at?, created_at}`; 400 for a caller that isn't a person, an unknown kind or email off; 403 for an install that isn't the person's own; 409 past 20 a person) |
| `DELETE /notifications/{id}` | | 204 (the caller's own; an admin's, any) |
| `GET /audit/sinks` | | `Sink[]` (`admin`) |
| `POST /audit/sinks` | `{url, from_start?, format?, token?}` (an HTTPS endpoint, or on the canvas `bucket:<name>`, `search:<cluster>/<index>` or `stream:<id>/<topic>`; `format` `splunk`, `datadog` or `bearer` takes an HTTPS endpoint and its `token`, sealed) | 201 `Sink & {secret}` (shown once; a `Sink` names its `format`, never its token) |
| `DELETE /audit/sinks/{id}` | | 204 (it takes the rows up to its own `sink.delete`, listed `closing`, then goes; a closing one is dropped at once) |
| `PATCH /audit/sinks/{id}` | `{paused}` | `Sink` (`paused` after its own `sink.pause`; resumed where it stopped) |
| `POST /audit/sinks/{id}/test` | | `{ok, error}` (one `sink.test` event, `"test": true`) |
| `GET /v1/secrets/findings` | | `{project, project_name, findings: Finding[]}[]`: every project's findings the caller may read, projects with none left out |
| `GET /health?code=` | | `Finding[]`, worst first: every standard environment's findings the caller may read (`read` on the project). A `Finding` is `{issue, level: "critical" \| "serious" \| "warning", environment, path, key, detail, owner?, decoy?, leak?: {found, first_at, last_at, rotatable}, dismissed?: {reason, comment?, by, at}, version?}` (`version`: the key's when the finding was made, on a finding about one stored key; the dashboard's fixes send it as `if_version`, so a key changed since isn't overwritten) ("Health") |
| `POST /health/dismiss` | `{issue, environment, path, key, reason: "revoked" \| "false_positive" \| "used_in_tests" \| "wont_fix", comment?}` (the finding as `…/health` lists it; `comment` one line, at most 500 characters) | `{reason, comment?, by, at}` (`write` where it is, `admin` of the project for one with no environment; 404 for a finding the caller doesn't see now; audited as `health.dismiss`) |
| `POST /health/reopen` | `{issue, environment, path, key}` | 204 (the same rights; 404 when it isn't dismissed; audited as `health.reopen`) |
| `POST /adopt` | `{kind, id}` (an `operator_made` finding's `adopt` and `key`) | `{kind, id, by}` (a standing admin of the project who is a person: 400 for the operator account, 403 for an elevated admin, 404 when it isn't the project's or its maker isn't `operator` any more; audited as `registration.adopt`; "Adopting what the operator account made") |
| `POST /leaks` | `{candidates: string[], leaked?: boolean}` (at most 20,000; `leaked`: the text was published, so what it matches is a leak, answered as in "When a value leaks": it rotates a managed key only where the caller may `write`, and a live link's resource only where it's an `admin`; 400 with the guard header); header `X-Roll-Guard: 1` from a credential guard (roll MCP's check of what a tool call would write), audited as `secrets.guard` instead of `secrets.scan`; rolld keeps the header only on a request roll MCP's guard tool makes in process, and removes anyone else's | `{index, key, environment, path, not_rotated?}[]`: candidates that are values the caller may reveal (`read` on the project); `not_rotated`, on a `leaked` report under `leaks.rotate = managed`: why this key wasn't rotated (the right `…/rotate` needs, and where) |
| `POST /scan` | `{candidates: string[], breakglass?: boolean, pusher?: string, refs?: string[]}` (at most 20,000 candidates and 100 refs; `breakglass`: the push it checks goes through anyway, audited as `secrets.scan.breakglass`, 403 unless the project's `breakglass` list names the token, or `pusher` through this token; `pusher` and `refs` go in the audit row as text, as the hook's word) | `{index, environment, key?, path?}[]`: candidates that are values, in the environments and folders the caller may `scan`, with `key` and `path` only where it may also `read` ("On the git server: a pre-receive hook"); only candidates of 16 characters or more with fair entropy, in each part someone who knows the value's shape wouldn't know, are tried, never sensitive or personal values; 429 past 600 calls or 400,000 tried candidates a minute, or 2,000,000 an hour, per token, 60 calls or 200,000 a minute, or 1,000,000 an hour, per token and `pusher`, or 2,000,000 a minute or 10,000,000 an hour per project, naming the budget and when it has room again |
| `POST /validity` | `{credentials: {value, pair?}[]}` (at most 200; `pair`: an AWS access key id's secret access key) | `{validity_checks: "on" \| "off", results: Checked[]}`, one per credential in order (`write` on the project); while checks are off, `results` is empty and nothing is asked. `Checked` is `{fingerprint, kind, result: "live" \| "invalid" \| "unknown", account?, checked_at?, why?, rotator?: "aws-iam" \| "github-app"}` ("Is it live?") |
| `GET /unstored/{fingerprint}` | | `Checked`: a credential's last check (`read`; 404 when it hasn't been checked) |
| `GET /kms` | | `{key: string \| null, data_key: {current, older: number[], rotated_at: number \| null, left, unreadable, stuck?: {why, retry_at}}}`: the customer-managed key wrapping the project's data key, and its data keys: the current one's id, older ones still held, how many sealed things are still under them and how many of those open with no key held, and why re-encrypting got nowhere on its last turn, with when it's tried again (admin; "Rotating a project's data key", "Taking turns") |
| `POST /kms/rotate-data-key` | | `{data_key}` as above: a new current data key; the sweeper re-encrypts what the older one sealed, then destroys it (admin, audited `project.data_key`; 409 `rekeying` while the last rotation's is still under way) |
| `PUT /kms` | `{key}` (a KMS key's ARN) | `{key}` after encrypting and decrypting with it (admin; 400 when roll can't use it) |
| `DELETE /kms` | | `{key: null}`: the data key sealed by roll's deployment key alone again (admin) |
| `GET /aws-roles` | | `AwsRole[]` (`read` on the project) |
| `POST /aws-roles` | `{name, role_arn}` | 201 `AwsRole` after assuming it (admin; 400 when its trust policy doesn't pin `sts:ExternalId`) |
| `DELETE /aws-roles/{id}` | | 204 (admin; 409 `in_use` while a key links to it) |
| `PATCH /aws-roles/{id}` | `{name?, role_arn?, trust?}` | `AwsRole` (admin; a new ARN or trust is proved as a new role's is, before anything changes, and makes the caller the role's `created_by` (the audit row names both; a workload identity's login is a 400); a name change keeps the maker; 409 `in_use` switching a role IAM users rotate through away from `external_id`, or to an ARN in another account while an IAM user's keys or a Cognito client's secrets made through it are linked or wait to be deleted; leases already issued run out) |
| `GET /aws-users` | | `AwsUser[]` (`read` on the project) |
| `POST /aws-users` | `{name, role, user}` | 201 `AwsUser` (`admin`; lists the user's keys as the role first: 400 with AWS's code) |
| `DELETE /aws-users/{id}` | | 204; 409 while a key links to it or a retired key waits (`admin`) |
| `PATCH /aws-users/{id}` | `{name?, role?}` | `AwsUser` (admin; another ExternalId role of the project, proved by listing the user's keys through it; keys already issued keep working; 409 `in_use` for a role in another account while a key is linked or a retired one waits to be deleted) |
| `GET /rotations` | | `Rotation[]`: every managed credential the caller may read (environment, keys, resource, `rotate_days`, `rotate_window`, `issued_at`, `next_due`: with a window, its next opening once due, `last_error`) |
| `GET /rotators` | | `Rotator[]` (`read` on the project) |
| `POST /rotators` | `{name, url, test?}` | 201 `Rotator & {secret}` (`admin`; the signing secret shown once; `test`: each value it issues is tested first, default `false`) |
| `DELETE /rotators/{id}` | | 204; 409 while a key links to it (`admin`) |
| `PATCH /rotators/{id}` | `{name?, url?, test?}` | `Rotator` (`admin`; a new URL is checked first, and makes the caller the rotator's `created_by` (the audit row names both; a workload identity's login is a 400); a name change keeps the maker) |
| `POST /rotators/{id}/rotate-secret` | | `Rotator & {secret}` (`admin`; the new signing secret, shown once) |
| `GET /saas` | | `SaasRotator[]` (`read` on the project; never the credential) |
| `POST /saas` | `{name, vendor, target, credential?, credential_expires_at?, retire_original?}` (`credential` for every vendor but `cognito`, which takes none) (`credential_expires_at`: when the credential ends at the vendor, ms, in the future; `retire_original`: `cognito` only, "SaaS rotators") | 201 `SaasRotator` (`admin`; never the credential; `credential_expires_at` when given) |
| `DELETE /saas/{id}` | | 204; 409 while a key links to it or a retired key waits (`admin`) |
| `PATCH /saas/{id}` | `SaasRotatorChange` | `SaasRotator` (`admin`; a new `credential` is checked with the vendor first, read only, and a refused one is a 400 that changes nothing; a new `credential` makes the caller the registration's `created_by`, so its links act at the replacer's rights from then on, and the audit row names both (a workload identity's login is a 400); a name or date change keeps the maker; `retire_original: true` only from the maker (403), `cognito` only; never the credential) |
| `GET /public-certs` | | `PublicCert[]` (`read` on the project; never a credential, the EAB key or the private key; `aws_role`, `rfc2136`, `renewals_asked` and `renew_after`, the caps' state) |
| `POST /public-certs` | `NewPublicCert` | 201 `PublicCert`, `status: "pending"` (`admin`; `dns_provider` `cloudflare`, `route53` or `rfc2136`, with `dns_credential`, or for Route 53 `aws_role` instead; RFC 2136 also takes `rfc2136`; the DNS credential is checked first: each name's zone, read only, or for RFC 2136 a probe value written and removed at each name; the order is the background job's) |
| `PATCH /public-certs/{id}` | `PublicCertChange` | `PublicCert` (`admin`; new `domains`, `dns_credential`, `aws_role` or `rfc2136`, checked as adding one checks it, order a new certificate at once; `rotate_days` over the current certificate's lifetime less 14 days is a 400; a new `dns_credential` makes the caller the registration's `created_by`, as for `PATCH /saas/{id}`) |
| `POST /public-certs/{id}/renew` | | 202 `PublicCert` (`write`; ordered in the background, linked keys rotate once it's issued); 429 `rate_limited` past one an hour or three a week, saying when |
| `POST /public-certs/{id}/revoke` | `{serial?, reason?}` | `PublicCert` (`admin`; `serial` `current`, the default, also orders a replacement, or `previous`; `reason` RFC 5280's, default `unspecified`); 502 when the CA refused (pending: roll asks again) |
| `DELETE /public-certs/{id}` | | 204; 409 while a key links to it, or while a leak's revocation of one of its certificates is held for an admin (`in_use`, naming the serial: `POST …/revoke` sends it) (`admin`) |
| `GET /outside-databases` | | `OutsideDatabase[]` (`read` on the project; never the URL) |
| `POST /outside-databases` | `{name, url, roles?: [a, b], group?, ca?, gateway?}` | 201 `OutsideDatabase` (`admin`; connects and checks the roles first: 400 with the server's reason) |
| `DELETE /outside-databases/{id}` | | 204; 409 while a key links to it or a retired password waits (`admin`) |
| `PATCH /outside-databases/{id}` | `{name?, url?, ca?}` (`ca: ""` clears it) | `OutsideDatabase` (`admin`; a new URL is checked first: 400 with the server's reason; a new URL makes the caller the registration's `created_by`, as a SaaS credential does, and the audit row names both (a workload identity's login is a 400); a name or CA change keeps the maker) |
| `POST /outside-databases/{id}/rotate-admin` | | `OutsideDatabase` (`admin`; 400 when the server refuses, 409 while another rotation runs, 502 when the new password was kept but doesn't log in) |
| `GET /directories` | | `Directory[]` (`read` on the project; never the bind password) |
| `POST /directories` | `{name, url, bind_dn, bind_password, flavor: "openldap" \| "active_directory", user_base_dn?, managed_accounts?: [dn, dn?], groups?: [dn], ca?, gateway?}` | 201 `Directory` (`admin`; binds once and finds the accounts, groups and base first: 400 with the server's reason) |
| `PATCH /directories/{id}` | `{bind_password}` | `Directory` (`admin`; binds with it and finds the accounts, groups and base first: a refused one is a 400 that changes nothing; a new credential makes the caller the registration's `created_by`, as for `PATCH /saas/{id}`; never the credential) |
| `DELETE /directories/{id}` | | 204; 409 while a key links to it, or a retired password or a dynamic user waits (`admin`) |
| `GET /snowflake-accounts` | | `SnowflakeAccount[]` (`read` on the project; never the admin key, only its fingerprint) |
| `POST /snowflake-accounts` | `{name, account, privatelink?, admin_user, admin_role?, admin_private_key, auth?: "key_pair" \| "password", managed_user?, roles?: [role]}` | 201 `SnowflakeAccount` (`admin`; signs in once and finds the managed user and the roles first: 400 with Snowflake's reason) |
| `PATCH /snowflake-accounts/{id}` | `{admin_private_key}` | `SnowflakeAccount` (`admin`; signs in with it and finds the managed user and the roles first: a refused one is a 400 that changes nothing; `admin_key_fp` is the new key's; a new credential makes the caller the registration's `created_by`, as for `PATCH /saas/{id}`; never the credential) |
| `DELETE /snowflake-accounts/{id}` | | 204; 409 while a key links to it, or a retired key or a dynamic user waits (`admin`) |
| `GET /atlas-projects` | | `AtlasProject[]` (`read` on the project; the client id, never the secret) |
| `POST /atlas-projects` | `{name, group_id, client_id, client_secret, managed_users?: [a, b], roles?: ["role@db"]}` | 201 `AtlasProject` (`admin`; takes a token and finds the managed users first: 400 with Atlas's status and error code) |
| `PATCH /atlas-projects/{id}` | `{client_secret}` | `AtlasProject` (`admin`; a new secret of the same service account: takes a token with it and finds the managed users first, a refused one is a 400 that changes nothing; a new credential makes the caller the registration's `created_by`, as for `PATCH /saas/{id}`; never the credential) |
| `DELETE /atlas-projects/{id}` | | 204; 409 while a key links to it, or a retired password or a dynamic user waits (`admin`) |
| `GET /gateways` | | `Gateway[]` (`read` on the project), each with its link's status |
| `POST /gateways` | `{name, token?: false}` | 201 `{gateway: Gateway, token?: "rlt_…"}` (`admin`; the token is shown once, and made only for a person or the operator) |
| `DELETE /gateways/{id}` | | 204, its token revoked; 409 while a database, directory or identity uses it (`admin`) |
| `GET /v1/secrets/gateways/{id}/connect` | | The gateway's WebSocket (rolld; its token, or an identity's login made for it) |
| `GET /cloud-accounts` | | `CloudAccount[]` (`read` on the project) |
| `POST /cloud-accounts` | `{name, cloud: "gcp", audience, service_account}` or `{name, cloud: "azure", tenant, client_id, scope?}` | 201 `CloudAccount` (`admin`; 400 when a made-up project's token is taken, or this project's isn't) |
| `DELETE /cloud-accounts/{id}` | | 204; 409 while a key links to it (`admin`) |
| `GET /kubernetes` | | `KubernetesCluster[]` (`read` on the project; never the token or the CA) |
| `POST /kubernetes` | `{name, api_url, ca_pem?, token, namespaces, cluster_wide?}` | 201 `KubernetesCluster` (`admin`; calls `GET /api` with the token first: 400 with the host and status) |
| `PATCH /kubernetes/{id}` | `{namespaces?, cluster_wide?, token?}` | `KubernetesCluster` (`admin`; one registered before allowlists needs `namespaces`, and its `cluster_wide` is then `false` unless given; a new admin `token` is checked with the API server first, a refused one is a 400 that changes nothing, and it makes the caller the cluster's `created_by`, as for `PATCH /saas/{id}`; never the token) |
| `DELETE /kubernetes/{id}` | | 204; 409 while a key links to it or a lease is live (`admin`) |
| `GET /github-apps` | | `GitHubApp[]` (`read` on the project; never the key) |
| `POST /github-apps` | `{name, app_id, installation_id, private_key, repositories, permissions, api_base?}` | 201 `GitHubApp` (`admin`; gets and revokes a token first: 400 with GitHub's reason) |
| `PATCH /github-apps/{id}` | `{private_key}` | `GitHubApp` (`admin`; gets and revokes a token for the App's ceiling with it first: a refused one is a 400 that changes nothing; tokens already out keep working until they end; a new credential makes the caller the registration's `created_by`, as for `PATCH /saas/{id}`; never the credential) |
| `DELETE /github-apps/{id}` | | 204; 409 while a key links to it or a lease holds a token (`admin`) |
| `GET /v1/secrets/oidc/.well-known/openid-configuration` | | roll's issuer's discovery document (public) |
| `GET /v1/secrets/oidc/jwks` | | roll's issuer's public keys (public; served without clouds too, for the audit log's legacy digests): the key signing, the next one before it signs, the one it replaced until that one's tokens expire |
| `GET /v1/secrets/policy` | | `Guardrails` (the operator's, or an admin account's): `{production_approvals: number \| null, leaks_rotate: "managed" \| null, sync_kinds: string[] \| null, no_stored_cloud_keys: boolean, max_token_days: number \| null, no_breakglass: boolean, step_up_protected: boolean, updated_at: number \| null, updated_by: string \| null}` ("Guardrails") |
| `GET /v1/secrets/policy/report` | | `{policy: Guardrails, projects: [{project, project_name, findings: Finding[]}], grants: [{id, name, kind: "token" \| "oauth", user: string \| null, created_at, expires_at: number \| null}]}` (the operator's, or an admin account's): each project below a floor (its `off_policy` findings), and grants with a secrets rule that outlive `max_token_days` ("Guardrails") |
| `PUT /v1/secrets/policy` | `{production_approvals?, leaks_rotate?, sync_kinds?, no_stored_cloud_keys?, max_token_days?, no_breakglass?, step_up_protected?}` | `Guardrails` (the operator's, or an admin account's): replaces the policy, a field left out having no floor; 400 for an unknown sync kind or a number out of range; audited in every project as `policy.set`. A write below a floor anywhere else answers 403 naming it |
| `POST /v1/secrets/issuer/rotate` | `{now?, retire?}` | `{kid, signs_from, pulled}` (the operator's): the next issuer key, published now, signing two days later; the one already waiting, if any. `{now: true, retire: kid}` (both or neither): a new key signs now and `kid` leaves the JWKS at once (`pulled`), and the digest keys' `legacy` list. A `kid` the schedule retired already is only pulled (`kid` and `signs_from` null): off the `legacy` list. 404 for a kid that isn't roll's, 409 for one pulled already |
| `GET /v1/secrets/audit/jwks` | | `{keys, legacy, pulled}` (public): the audit log's digest keys (Ed25519 JWKs, retired ones too, never pulled ones), the issuer keys whose legacy digests count (RSA JWKs), and `[{kid, pulled_at}]` for keys pulled in an emergency, either kind. What `audit verify --file` takes |
| `POST /v1/secrets/regions/{region}/retire` | | `{region, retired_at, gap: {node, batch, through}[], access}` (the operator's): a read region gone for good stops holding a key rotation's `"resealed": "all"` back; what its nodes hadn't merged is reported as a gap (`retired` breaks, `audit.spool_gap` and `audit.spool_retire` rows; roll-access's in `access`). 409 while its spool merged in the last 5 minutes; 404 for a region that spools nowhere here; `already: true` for one retired that hasn't merged since ("In several regions") |
| `POST /v1/secrets/audit/key/rotate` | `{now?, retire?}` | `{kid, pulled, signed}` (the operator's): a new digest key signs now and the previous one retires. `{now: true, retire: kid}` (both or neither): `kid` is pulled too, and every project's chain is signed under the new key before the answer (`signed`, how many); 404 for a kid not roll's or pulled already |
| `GET /cas` | | `Ca[]` (`read` on the project; certificates, never keys) |
| `POST /cas` | `{name, domains, allow_ip?, max_days?, environments?, intermediate?}` | 201 `Ca` (`admin`): `{id, name, certificate, status, intermediate, csr?, ca_chain?, unconstrained, generation, cross_signed?, previous?, domains, allow_ip, max_days, environments?, created_at, created_by}` (`unconstrained`: installed without name constraints, `PUT …/chain`); an intermediate is `pending` with an empty `certificate` and its `csr` |
| `POST /cas/{id}/renew` | `{rekey?, days?}` | `Ca` (`admin`, audited): a root's new certificate, the same subject for `days` (3650 by default and at most); with `rekey` a new key, `generation` one more, `cross_signed` (the new certificate signed by the old key) and `previous[]` (`{generation, certificate, not_after, cross_signed}`: the old root, also signed by the new key) while the old root lasts; 409 for an intermediate |
| `PUT /cas/{id}/chain` | `{certificate, chain?, unconstrained?}` | `Ca`, now `active` with `ca_chain` (`admin`, audited); 400 for a certificate that isn't for the CA's key, isn't a CA's (`keyCertSign`, `cRLSign`), isn't valid now, doesn't chain to a self-signed root, or has no critical name constraints within the CA's domains (in it or below the root) without `unconstrained: true`; 409 for a root CA |
| `DELETE /cas/{id}` | | 204; 409 while a key links to it (`admin`) |
| `GET /cas/{id}/certificates` | | `CaCertificate[]`: `{serial, names, source, not_after, issued_at, issued_by, revoked_at?, reason?}`, what it signed that hasn't expired, newest first (`read`) |
| `POST /cas/{id}/revoke` | `{serial, reason?: CaRevokeReason}` | 204; 404 for a serial it didn't sign or that has expired (`write`, audited; `reason` is on the CRL and OCSP) |
| `GET /v1/secrets/crl/{id}` | | the CA's CRL, DER (`application/pkix-crl`) or `?format=pem`; `?g=<generation>`: signed by that key of a root renewed with a new key (the first key's without it); no token |
| `POST /v1/secrets/ocsp/{id}` | an OCSP request (DER) | an OCSP response (`application/ocsp-response`); no token |
| `GET /v1/secrets/ocsp/{id}/{request}` | | the same, the request base64 and URL-encoded (RFC 6960 A.1); no token |
| `POST /cas/{id}/sign` | `{csr, days?, ttl_minutes?, environment?}` | `{certificate, ca, ca_chain, serial, names, not_after}` (`write` on the CA, `index: "ca:<id>"`, or as linking it; audited); 400 for a name outside the policy, a lifetime past `max_days` or the CA's own end, an environment the CA doesn't list, or a pending CA |
| `GET /cas/{id}/acme` | | `{directory, pre_authorize, challenges, bindings: AcmeBinding[]}` (`read`; `challenges` is `http-01`, `dns-01` and `tls-alpn-01`, or none without rolld's checks); a binding is `{id, label, names, expires_at, created_at, created_by, revoked_at, revoked_by, used_at, accounts}` |
| `PATCH /cas/{id}/acme` | `{pre_authorize}` | the same (`admin`, audited) |
| `POST /cas/{id}/acme/eab` | `{label?, names?, days?}` | 201 `AcmeBinding` with `key_id`, `hmac_key` (base64url, this answer only) and `directory` (`admin`, audited) |
| `DELETE /cas/{id}/acme/eab/{eab}` | | 204: its accounts stop at once (`admin`, audited) |
| `GET /v1/secrets/acme/{ca}/directory` | | the directory (RFC 8555 §7.1.1), `externalAccountRequired: true`; no token ("ACME") |
| `HEAD /v1/secrets/acme/{ca}/new-nonce` | | 200 with `Replay-Nonce` (`GET`: 204); no token |
| `POST /v1/secrets/acme/{ca}/new-account` | JWS (`jwk`) of `{contact?, termsOfServiceAgreed?, onlyReturnExisting?, externalAccountBinding}` | 201 and `Location` (200 for the key's existing account); `externalAccountRequired` without a binding |
| `POST /v1/secrets/acme/{ca}/acct/{id}` | JWS (`kid`): empty, `{contact}` or `{status: "deactivated"}` | the account |
| `POST /v1/secrets/acme/{ca}/acct/{id}/orders` | JWS, empty | `{orders}`: its orders that haven't expired |
| `POST /v1/secrets/acme/{ca}/new-order` | JWS of `{identifiers}` (`dns`, `ip`) | 201 order (a name the account proved reuses its valid authorization); `rejectedIdentifier` outside the CA's policy or the binding's names; `rateLimited` past 300 a day |
| `POST /v1/secrets/acme/{ca}/order/{id}` | JWS, empty | the order: `pending`, `ready`, `processing`, `valid` (with `certificate`) or `invalid` |
| `POST /v1/secrets/acme/{ca}/order/{id}/finalize` | JWS of `{csr}` | the order, `valid`; `orderNotReady`, `badCSR` (names other than the order's), `unauthorized` (a name the CA's policy or the binding no longer takes) |
| `POST /v1/secrets/acme/{ca}/authz/{id}` | JWS: empty or `{status: "deactivated"}` | the authorization and its challenges |
| `POST /v1/secrets/acme/{ca}/chall/{id}` | JWS: empty, or `{}` to validate now | the challenge, `valid` or `invalid` with its `error` |
| `POST /v1/secrets/acme/{ca}/cert/{serial}` | JWS, empty | `application/pem-certificate-chain`: the certificate, then the CA's chain (an intermediate's up to its root) |
| `POST /v1/secrets/acme/{ca}/revoke-cert` | JWS (`kid`, or the certificate's key as `jwk`) of `{certificate, reason?}` | 200; on the CRL at once; `alreadyRevoked` |
| `POST /v1/secrets/acme/{ca}/key-change` | JWS wrapping the new key's JWS of `{account, oldKey}` | the account; 409 and `Location` if another account has the new key |
| `GET /cas/{id}/est` | | `{base, well_known, bindings: EstBinding[], total}` (`read`; `base` is `<ROLL_CODE_PUBLIC_URL>/v1/secrets/est/{ca}`, `well_known` is `/.well-known/est/{ca}` on that host; the newest 2,000 bindings, `total` counts all); a binding is `{id, label, names, expires_at, max_uses, uses, created_at, created_by, revoked_at, revoked_by, used_at, renew_same_key, batch}` ("EST") |
| `POST /cas/{id}/est/bindings` | `{label?, names?, days?, max_uses?, reusable?, count?, renew_same_key?}` (`max_uses` defaults to 1, a one-time code; `reusable: true` is no cap; `renew_same_key` defaults to `true`; `count` 1–1,000 one-time bindings) | 201 `EstBinding` with `username` (its id), `password` (this answer only) and `base`; with `count`, a list of them sharing a `batch` (`admin`, audited once) |
| `PATCH /cas/{id}/est/bindings/{binding}` | `{renew_same_key}` | `EstBinding`: its next reenroll renews onto the same key only, or takes a new key too (`admin`, audited as `ca.est.edit`) |
| `DELETE /cas/{id}/est/bindings/{binding}` | | 204: its next request is refused (`admin`, audited) |
| `GET /v1/secrets/est/{ca}/cacerts` | | base64 certs-only CMS SignedData (`application/pkcs7-mime; smime-type=certs-only`): the CA's certificate and every one above it, and a rekeyed root's rollover set; no credential (also at `/.well-known/est/{ca}/cacerts`) |
| `POST /v1/secrets/est/{ca}/simpleenroll` | a PKCS#10 CSR, base64 (`application/pkcs10`); HTTP Basic: a binding's id and password | the issued certificate, base64 certs-only; 401 (no or wrong credentials), 403 (outside the CA's policy or the binding's names; revoked, expired, its maker gone, its uses spent), 429 and `Retry-After` (a wrong password after 10 within 15 minutes) |
| `POST /v1/secrets/est/{ca}/simplereenroll` | the same | the renewed certificate, the one it renews revoked (`superseded`); 403 unless a certificate this binding enrolled, still valid, unrevoked and not renewed before, has exactly the CSR's names, and (a `renew_same_key` binding) the CSR carries that certificate's key; 429 past 100 reenrolls an hour; takes no use |
| `GET /ssh-cas` | | `SshCa[]` (`read` on the project; public keys, never private ones) |
| `POST /ssh-cas` | `{name, principals, max_hours?, host_domains?, max_host_days?, environments?, source_address?, force_command?}` | 201 `SshCa` (`admin`); `environments`: where it links, each by that environment's writers (else anywhere, by the whole project's: what `sign-user` asks); `source_address`, `force_command`: on every user certificate it signs (a link's or `sign-user`'s may only narrow the addresses and repeat the command) |
| `DELETE /ssh-cas/{id}` | | 204; 409 while a key links to it (`admin`) |
| `POST /ssh-cas/{id}/sign-user` | `{public_key, principals, ttl_minutes?, source_address?, force_command?}` (critical options, as a link's) | `{certificate, serial, principals, valid_before}` (`reveal`, audited) |
| `POST /ssh-cas/{id}/sign-host` | `{public_key, hosts, days?}` | `{certificate, known_hosts, serial, hosts, valid_before}` (`admin`, audited); 400 for a name outside `host_domains` or a weak key |
| `GET /transit` | | `TransitKey[]`: `{id, name, type, auto_rotate_period, next_rotation?, latest_version, min_decrypt_version, versions, created_at, created_by}` (`read`; versions and dates, never key material) |
| `POST /transit` | `{name, type?, auto_rotate_period?, key?, vault_version?}` | 201 `TransitKey` (`admin`; `type`: `aes256-gcm96` (default), `rsa-2048`, `rsa-3072`, `rsa-4096`, `ecdsa-p256`; `auto_rotate_period`: seconds or `24h`/`30d`, an hour at least; `key`: one brought, 32 bytes base64, AES only, and `reveal` too) |
| `PATCH /transit/{name}` | `{min_decrypt_version?, auto_rotate_period?}` (one at least) | `TransitKey` (`admin`, audited; `auto_rotate_period` 0 rotates only by hand) |
| `DELETE /transit/{name}?confirm=` | | 204; 400 unless `confirm` repeats the name (`admin`) |
| `POST /transit/{name}/rotate` | `{key, vault_version?}` or nothing | `TransitKey` (`admin`; with `key`, `reveal` too); 409 for a Vault version it has, or a `key` into a key with a version roll made |
| `POST /transit/{name}/encrypt` | `{plaintext, context?}` or `{items: […]}` | `{ciphertext}` or `{items: [{ciphertext} \| {error}]}` (`write`); a batch answers per item (200), the single form's failure is a 400 |
| `POST /transit/{name}/rewrap` | `{ciphertext, context?}` or `{items: […]}` | `{ciphertext}` or `{items}` (`write`; failures audited with their count) |
| `POST /transit/{name}/decrypt` | `{ciphertext, context?}` or `{items: […]}` | `{plaintext}` or `{items}` (`reveal`, audited) |
| `POST /transit/{name}/datakey` | `{context?}` | `{plaintext, ciphertext}` (`reveal`, audited) |
| `POST /transit/{name}/sign` | `{input, hash_algorithm?, signature_algorithm?, marshaling_algorithm?}` or `{items: […]}` | `{signature}` or `{items}` (`write`; Ed25519 for an AES key, which takes no options; RSA PSS or `pkcs1v15`; ECDSA `asn1` or `jws`) |
| `POST /transit/{name}/verify` | `{input, signature, hash_algorithm?, signature_algorithm?, marshaling_algorithm?}` or `{items: […]}` | `{valid}` or `{items}` (`read`; the options the signature was made with) |
| `POST /transit/{name}/hmac` | `{input}` or `{items: […]}` | `{hmac}` or `{items}` (`write`; HMAC-SHA256) |
| `POST /transit/{name}/hmac/verify` | `{input, hmac}` or `{items: […]}` | `{valid}` or `{items}` (`write`: it answers guesses) |
| `GET /transit/{name}/public` | | `TransitPublicKey[]`: `{version, public_key (base64: raw Ed25519, or SPKI DER for RSA and ECDSA), pem, jwk}` for every version (`read`) |
| `GET /v1/secrets/whoami` | | `{principal, project?, scopes?, personal}` (`personal`: the caller can own personal values, "Secrets") |
| `GET /v1/secrets/search?key=` | | `{places: Place[], truncated}`: every project, environment and folder holding `key` (`PREFIX*` for a prefix, case-sensitive) that the caller may read, key by key; never values. `truncated`: there are more (over 500 places, or 100,000 rows read). 429 past 30 searches a minute |
| `GET /v1/secrets/deleted` | | `DeletedProject[]`: `{project, name, environment?, deleted_at, deleted_by, purge_at}` for each deleted project, and each deleted environment (`environment`) of a project that isn't, in its recovery window that the caller may recover, soonest purged first |
| `POST /recover` | | `{project, name, recovered_at, rotated, rotation_failed: string[]}`: a deleted project back, with its workspace project and canvas (`admin`, or the person whose project it was; audited as `project.recover`) |

- 400: a bad slug, path, key, value, body or query.
- 401: no credential, or a token that doesn't exist, is revoked or expired.
- 403: the caller may not do this (`{"code": "forbidden"}`), or whoever set up placeholders or
  chose a reference can no longer reveal there or sign in (`maker_unreachable`).
- 404: no such project, environment, folder, secret, version, change, request, lease or token.
- 410: a secret request answered as often as it allowed, expired or cancelled (or whose asker can
  no longer write there), or a deleted
  project past its recovery window (`gone`).
- 409: a slug that is taken (`conflict`; a deleted environment's too, until its purge), an
  environment's delete that needs `?confirm=` (`confirm_required`), a write to a protected environment
  (`approval_required`), a request that is `stale`, the last standard environment, a recovered
  project's name taken meanwhile (`name_taken`), and, on the workspace's
  `DELETE /v1/workspace/projects/{id}`, a project that holds secrets without `?confirm=`
  (`project_holds_secrets`).
- 503: no deployment key on a node that shares the system database (`no_key`).

### Shapes

```ts
type Environment = {
  id: string; slug: string; name: string; position: number; kind: "standard" | "ephemeral";
  base: string | null; labels: Record<string, string>; expires_at: number | null;
  protected: boolean; approvals: number; approvers: string[]; created_at: number; secrets: number;
  approval_ttl_days: number; bypass?: string[]; // how long an approval counts (days); who alone may apply without approval (absent: its standing admins)
  max_age_days: number | null; notify: string | null; trusted: boolean; // trusted: an ephemeral one that may read a protected base
  branches?: Branch[]; // an ephemeral one's branched resources (absent: none)
  step_up: boolean; reveal_approval: boolean; // a session's recent sign-in asked ("Step-up"); people's reveals wait on an approval ("Approved reveals")
};
type Lasting = { registration: "sync" | "identity" | "reference" | "hosts" | "export" | "gateway"; name: string; environment: string; paths: string[]; keys?: string[]; to: string }; // what a lasting approval is for; never a credential
type LastingAccess = { id: string /* a sync's, an identity's or a gateway's id; the key's secret id (hosts); <project>:<folder> (export) */; lasting: Lasting; what: string; maker: string /* usr_… or token:<id> */; person: string /* usr_… */; made_at: number; approval?: string /* the lasting reveal request it was made under; absent: made before approved reveals were turned on, or while they were off */; active: boolean };
type RevealRequest = { id: string; kind: "look" | "lasting"; environment: string; path: string; keys?: string[] /* absent: every key in the folder and under it */; lasting?: Lasting; what: string /* roll's words for what it lets happen */; reason: string; by: string /* usr_… (their sessions) or token:<id>: the only credential that uses it */; person: string /* usr_… whose reveals use it */; state: "open" | "approved" | "denied" | "used" | "expired"; created_at: number; expires_at: number /* open: until a decision; approved: until its one use */; decided_by?: string; decided_at?: number; note?: string; used_at?: number; yours: boolean; may_decide: boolean };
type Branch = { kind: string; parent: string }; // a resource a preview branched: links to it aren't followed
type Linked = { name: string; kind: string; ref: string }; // a linked key and what it links (Values.links)
type Followed = { name: string; kind: string; parent: string; field: string }; // a key left out for roll previews to set from its branch
type Ensure = Omit<NewEnvironment, "slug"> & { replace?: boolean }; // PUT /environments/{env}; branches: replaces the list, absent keeps it
type NewEnvironment = {
  slug: string; name?: string; kind?: "standard" | "ephemeral"; base?: string; labels?: Record<string, string>;
  expires_at?: number; ttl_minutes?: number; secrets?: Op[]; // ephemeral: created in one call with its overrides
  trusted?: boolean; // ephemeral: may read a protected base (admin on it)
  branches?: Branch[]; // ephemeral: the resources its preview branched (roll previews or the operator)
};
type Folder = { path: string; name: string; secrets: number; folders: number };
type Import = { project?: string; environment: string; path: string }; // project: another project's shared folder
type Export = { project: string; created_at: number; created_by: string };
type Link = { kind: string; ref: string; field: string; mode: "live" | "managed" | "dynamic"; options?: Record<string, unknown> };
type Secret = {
  id: string; key: string; path: string; type: "shared" | "personal"; version: number;
  comment: string; tags: string[]; link: Link | null; fp: string; references: string[];
  updated_at: number; updated_by: string;
  source: { kind: "own" } | { kind: "import"; environment: string; path: string } | { kind: "base"; environment: string };
  overridden: boolean; // a personal value of the caller replaces it: the list answers that personal row right after this one (Infisical's personal-override view)
  decoy?: Decoy; // only for the project's admins, signed in or the operator ("Decoys"); absent for everyone else, tokens too, as on any key
};
type Decoy = { kind: "rlt" | "postgres"; created_at: number; created_by: string; uses: number; used_at: number | null; used_ip: string | null; used_route: string | null; used_endpoint: string | null }; // the last use: when, its address, and the route pattern it called (rlt; never a path or query) or the endpoint it tried (postgres)
type NewDecoy = { key: string; kind: "rlt"; path?: string } | { key: string; kind: "postgres"; resource: string; path?: string };
type SetSecret = { value?: string; comment?: string; tags?: string[]; type?: "shared" | "personal"; link?: Link | null; message?: string; expires_at?: number | null; if_version?: number; confirm?: string /* as Batch's */ };
type Op =
  | { op: "set"; key: string; value?: string; comment?: string; tags?: string[]; type?: "shared" | "personal"; link?: Link | null; if_version?: number }
  | { op: "delete"; key: string; type?: "shared" | "personal"; if_version?: number; retire_now?: boolean }
  | { op: "move"; key: string; to: string; path?: string; if_version?: number; replace?: boolean };
// move: a shared key to the folder `to` of the same environment, on the server (path: where it is, default the batch's;
// if_version: checked there). The row goes as it is: its value (never leaving the server, a sensitive key's too), comment,
// tags, link, expiry, host bindings, and its history (its versions are read at the new folder); its version goes on by one.
// The caller needs reveal, write and delete where it is (moving a value copies it, as a reveal then a set would: write
// and delete never add up to reading it) and write where it goes (delete there too with replace: a key already at `to`
// is deleted in the same change, else 409 exists). Refused: a key with personal overrides where it is (409
// personal_overrides: they're their owners'), a value referencing what the caller may not reveal (403, as a set). A decoy
// moves as any key does and stays a decoy where it goes (its record follows it): nothing a writer sees tells one apart.
// A protected environment or a folder policy covering either folder makes it a change request, as any write; applied,
// it's stale (409) if the key changed where it is or where it goes since it was opened, so what moves is what was
// approved. One change; Item.what is "moved from <path>" (and "replaced"). Between environments: not offered (a key
// moving there would cross a protection or a permission the batch can't see whole).
type Batch = { path?: string; message?: string; ops: Op[]; if_seq?: number; confirm?: string /* public certificate ids a 409 confirm_required named, comma separated */ };
type Written = { change: Change | null; secret: Secret | null; warnings: string[] };
type Applied = { change: Change | null; items: Item[]; warnings: string[]; request?: Request }; // change: null when nothing changed; request: opened instead (promote into a protected environment)
type Item = { key: string; path: string; type: "shared" | "personal"; what: string[]; from_fp: string | null; to_fp: string | null }; // fingerprints: null unless the caller may reveal the key
type Change = { seq: number; environment: string; path: string; message: string; by: string; at: number; keys: number; kind: "write" | "rollback" | "promote" | "rotate" | "request" | "rename" };
type ChangeDetail = Change & { items: Item[]; state?: { key: string; path: string; version: number; fp: string; comment: string; tags: string[]; link: Link | null; at: number }[] };
// what: added | changed | deleted | comment | tags | link | rotated
type Version = { version: number; seq: number; op: "set" | "delete"; what: string[]; purged: boolean; fp: string | null; comment: string; tags: string[]; link: Link | null; at: number; by: string };
type Values = { values: Record<string, string>; problems: { key: string; problem: string }[]; leases: string[]; lease_ends?: Record<string, number>; dynamic: string[]; linked: string[]; links?: Linked[]; plain?: string[]; withheld: string[]; sensitive: string[]; followed: Followed[]; placeholders?: Placeholder[]; digest?: string; seq?: number }; // digest (with ?digest=1, not with seq or at): the folder's `…/digest`, taken just before this read; seq: with ?seq= or ?at=, the change the values are as of; links: linked's keys with what each links, {name, kind, ref} (the provider's resource kind and the resource; names only), so a consumer that replaces some resources with its own (roll apps' environments with data of their own) leaves out only the keys reaching those; placeholders: keys bound to hosts answered as rlph_… in values (a resolve that asked); plain: of linked, keys whose link field isn't a credential (a host, a port), which a consumer hiding secret values in logs may show (every other value is a secret); followed: keys linked to what the ephemeral environment's preview branched, not in values; leases: ids of dynamic credentials issued; lease_ends: when each of them ends (ms, the lease list's expires_at; absent with none: a consumer renews before then without asking, "Renewing leases"); dynamic: the keys holding one; linked: keys from any link (addresses a consumer on another network rewrites)
type ValuesDelta = Values & { delta: boolean; digest: string; basis?: string; removed: string[]; stamps: Record<string, string> }; // delta: only the keys changed since the answer held are in values (and their stamps in stamps), removed the names it no longer answers, every list the folder's whole; not delta: the full set, every key's stamp; basis (sent back with the next claim) absent when the stamps couldn't be worked out
type Grid = { path: string; environments: string[]; rows: { key: string; cells: Record<string, Cell | null>; status: "same" | "different" | "missing"; required: boolean }[]; folders: string[]; previews: number };
type Reach = { environment: string; path: string; key: string | null; protected: boolean; untrusted: boolean; tokens: Holder[]; identities: Holder[]; syncs: { id: string; kind: string; target: unknown; last_synced_at: number | null }[]; placeholders: { id: string; key: string; consumer: string; maker: string | null; through: string; expires_at: number }[]; projects: string[]; imported_by: string[]; truncated: boolean; readers: { actor: string; last_at: number; reads: number }[]; uncounted: string }; // untrusted: checks, sandboxes and previews may read it (not protected)
type Holder = { id: string; name: string; actions: Action[]; expires_at: number | null; last_used_at: number | null; created_by: string };
type Insights = { path: string; max_age_days: number | null; reads_since: number; keys: { key: string; version: number; updated_at: number; updated_by: string; last_read_at: number | null; last_read_by: string | null; reads_30d: number; stale: boolean }[] };
type Required = { key: string; path: string; comment: string; type?: "url" | "int" | "port" | "bool" | "json" | "email"; pattern?: string; owner?: string /* who supplies it */; password?: { length: number; classes?: ("lower" | "upper" | "digit" | "symbol")[]; symbols?: string } };
type Sink = { id: string; url: string; status: "new" | "ok" | "error" | "paused" | "closing"; error: string | null; failing_since: number | null; retry_at: number | null; cursor: number; delivered_at: number | null; created_at: number; created_by: string };
type ProjectFindings = { project: string; project_name: string; findings: Finding[] };
type Finding = { issue: "decoy_used" | "production_unprotected" | "expired" | "rotation_failing" | "revoke_failing" | "missing" | "exposed" | "public" | "weak" | "unplaced" | "kubernetes_unscoped" | "operator_made" | "identity_any_ref" | "ca_public_domain" | "ca_key_unopened" | "sink_failing" | "stored_cloud_key" | "expiring" | "certificate_expiring" | "stale" | "unread" | "unreferenced"; environment: string; path: string; key: string; detail: string; owner?: string; decoy?: Decoy; adopt?: string }; // adopt: on an operator_made finding a standing admin may adopt (POST /adopt); decoy: on decoy_used only (an admin's session's or the operator's), the key's Decoy
type Rotation = { environment: string; path: string; keys: string[]; kind: string; ref: string; name: string; rotate_days: number | null; rotate_window: string | null; grace_minutes: number; issued_at: number | null; next_due: number | null; last_error: string | null; failed_at: number | null };
type Rotator = { id: string; name: string; host: string; test: boolean; created_at: number; created_by: string }; // test: each value it issues is tested (`{"action": "test"}`) before it's served
type SaasRotator = { id: string; name: string; vendor: "sendgrid" | "twilio" | "okta" | "entra" | "auth0" | "gitlab" | "openai" | "datadog" | "cloudflare" | "databricks" | "confluent" | "sonarqube" | "jenkins" | "salesforce" | "prismacloud" | "paddle" | "cognito"; target: Record<string, unknown>; credential_expires_at?: number; created_at: number; created_by: string };
// PATCH …/saas/{id}: the vendor and target stay. `credential_expires_at`: absent keeps it (a new
// credential drops the old one's), null clears it, ms in the future sets it.
type SaasRotatorChange = { name?: string; credential?: string; credential_expires_at?: number | null };
type PublicCert = { id: string; name: string; directory_url: string; domains: string[]; dns_provider: "cloudflare" | "route53" | "rfc2136"; aws_role?: string; rfc2136?: Rfc2136Target; eab_kid?: string; rotate_days?: number; status: "pending" | "issued" | "failing"; serial?: string; not_after?: number; issued_at?: number; renews_at?: number; renewals_asked: number /* in the last 7 days, of 3 */; renew_after?: number /* while the caps hold one asked for now */; last_error?: string; failed_at?: number; previous_serial?: string; revocations?: { serial: string; reason: RevokeReason; state: "revoked" | "pending" | "held"; asked_at: number; asked_by: string; revoked_at?: number; last_error?: string }[]; created_at: number; created_by: string };
type RevokeReason = "unspecified" | "keyCompromise" | "affiliationChanged" | "superseded" | "cessationOfOperation";
type CaRevokeReason = "keyCompromise" | "caCompromise" | "affiliationChanged" | "superseded" | "cessationOfOperation"; // POST …/cas/{id}/revoke; a listing's `reason` may also hold ACME's others
type NewPublicCert = { name: string; directory_url: string; domains: string[]; dns_provider: "cloudflare" | "route53" | "rfc2136"; dns_credential?: string /* Route 53: ACCESS_KEY_ID:SECRET_ACCESS_KEY; RFC 2136: the TSIG secret, base64 */; aws_role?: string /* Route 53 instead of a key */; rfc2136?: Rfc2136Target /* RFC 2136 only */; eab_kid?: string; eab_hmac_key?: string /* base64url */; rotate_days?: number };
type PublicCertChange = { name?: string; domains?: string[]; dns_credential?: string; aws_role?: string; rfc2136?: Rfc2136Target; rotate_days?: number | null /* null: the default */ };
type Rfc2136Target = { server: string /* host:port, port 53 unless given */; zone: string; key_name: string; algorithm?: "hmac-sha256" | "hmac-sha512" /* default hmac-sha256 */ };
type KubernetesCluster = { id: string; name: string; api_url: string; has_ca: boolean; namespaces: string[] | null; cluster_wide: boolean; created_at: number; created_by: string }; // namespaces null: registered before allowlists (any namespace, cluster-wide too)
type Share = { id: string; note: string; views_left: number; created_by: string; created_at: number; expires_at: number; opened_at: number | null; open: boolean };
type NewValueRequest = { keys: string[]; note?: string; ttl_minutes?: number /* 5–43200, default 10080 */; answers?: number /* 1–10, default 1 */ };
type ValueRequest = { id: string; environment: string; path: string; keys: string[]; note: string; answers_left: number; created_by: string; created_at: number; expires_at: number; answered_at: number | null; cancelled_at: number | null; open: boolean; outcome: { change: number } | { request: string } | null; link?: string };
type Sealed = { v: 1; epk: string; nonce: string; ct: string }; // roll-seal-v1 to the request's public_key, associated data `roll-secret-request:<id>:<KEY>`
type Cell = { fp: string; version: number; updated_at: number; link: Link | null; reference: boolean; source: "own" | "import" | "base"; comment: boolean; personal: boolean; misfit?: string };
type Compare = { from: string; to: string; path: string; rows: { key: string; status: "same" | "different" | "only_from" | "only_to" | "hidden"; from: number | null; to: number | null }[] };
type Request = { id: string; environment: string; path: string; message: string; by: string; at: number; state: "open" | "approved" | "rejected" | "applied" | "closed" | "stale"; items: Item[]; reviews: { by: string; verdict: "approve" | "reject"; comment: string; at: number }[]; approvals: number; approvals_needed: number; applied_seq: number | null };
type Compare = { from: string; to: string; path: string; rows: { key: string; status: "same" | "different" | "only_from" | "only_to"; from: number | null; to: number | null }[] };
type Request = { id: string; environment: string; path: string; message: string; by: string /* usr_… for an admin's session, token:… */; author: string /* the person it counts as on approvals */; yours: boolean /* the caller opened it: no Approve */; waiting_on_you: boolean /* a gate the caller may approve still needs approvals, and they haven't */; may_review: boolean /* the caller may approve or reject it now, on their standing role */; at: number; state: "open" | "approved" | "rejected" | "applied" | "closed" | "stale"; items: Item[]; reviews: { by: string; verdict: "approve" | "reject"; comment: string; at: number; gates?: (string | null)[]; person?: string /* the person behind by: a session and their own tokens are one approver */ }[]; approvals: number; approvals_needed: number; gates: { path?: string; approvals: number; approvers?: string[]; approval_ttl_days: number; approved: number }[]; applied_seq: number | null; action?: "delete_environment" | "rotate"; outcome?: string /* a leak's rotation applied after its key was rotated meanwhile: "already rotated (…)", nothing issued */ };
type PromotePlan = { from: string; to: string; path: string; request: boolean /* it would open a change request */; rows: (Item & { per_environment?: string /* why it probably differs by design: left unticked */; source_stamp: string /* the key as the plan saw it in the source and the target: back in `expect` */ })[] }; // POST …/promote with dry_run
type FolderPolicy = { path: string; approvals: number; approvers: string[]; approval_ttl_days: number; created_at: number; created_by: string };
type LinkTarget = { kind: string; ref: string; name: string; fields: { field: string; label: string; modes: Link["mode"][]; secret: boolean; suggest: string; credential?: string }[] };
type Lease = { id: string; environment: string; path: string; key: string; kind: "dynamic" | "retired"; link: Link | null; consumer: string; issued_at: number; expires_at: number; revoked_at: number | null };
type Hosts = { hosts: string[]; header?: string; query?: string; untrusted?: boolean }; // untrusted: a sensitive key's placeholder also for readers that couldn't read it; header: "Authorization: Bearer {}"; query: a parameter name; not both. Secret has hosts? when bound
type Placeholder = { key: string; id: string; hosts: string[]; expires_at: number };
type PlaceholderRecord = { id: string; environment: string; path: string; key: string; consumer: string; issued_by: string; maker: string | null; issued_at: number; expires_at: number; revoked_at: number | null };
type Identity = { id: string; name: string; kind: "oidc" | "aws"; arn?: string; server_id?: string; issuer: string; audience: string; subject: string; claims: Record<string, string>; environments: string[] | null; paths: string[] | null; actions: Action[]; ttl_minutes: number; created_at: number; created_by: string; last_used_at: number | null; last_subject: string | null; allowed_ips: string[] | null; pinned_keys?: number; gateway?: string; sign_cas?: string[] }; // gateway: it logs that gateway in (no environments, paths or actions); sign_cas: its logins also sign under these CAs (Certificates, "A login kept for certificates")
type Gateway = { id: string; name: string; token_id?: string; created_at: number; created_by: string; status: { online: boolean; node?: string; version?: string; allow: string[]; connected_at?: number; last_seen_at?: number } };
type NewIdentity = { name: string; environments?: string[]; paths?: string[]; actions: Action[]; ttl_minutes?: number; allowed_ips?: string[]; gateway?: string; sign_cas?: string[] } & ({ kind?: "oidc"; issuer: string; audience: string; subject: string; claims?: Record<string, string>; jwks?: string } | { kind: "aws"; arn: string }); // claims: a name or a JSON pointer ("/realm_access/roles") → a value or a * pattern (workload identities, "Claims")
type Token = { id: string; name: string; environments: string[] | null; paths: string[] | null; actions: Action[]; expires_at: number | null; created_at: number; created_by: string; last_used_at: number | null; prefix: string; allowed_ips: string[] | null };
type NewToken = { name: string; environments?: string[]; paths?: string[]; actions: Action[]; expires_at?: number; ttl_days?: number; allowed_ips?: string[] };
type Action = "read" | "reveal" | "write" | "delete" | "admin";
type Sync = {
  id: string; environment: string; path: string; kind: string; target: Record<string, unknown>;
  keys: string[] | null; prefix: string; template?: string; keep_removed: boolean;
  status: "pending" | "ok" | "error"; error: string | null;
  last_digest: string | null; last_synced_at: number | null; synced: number; // names at the target
  signed: boolean; created_at: number; created_by: string;
  remote_id?: string; // a certificate kind's: the ACM ARN, Key Vault version or Cloudflare id it pushed to
  subject?: string; // a federated one's (Google, Azure without a stored key): the subject its trust names, roll-secrets:<project>:sync:<id>
  paused_at: number | null; paused_why: string | null; // paused by an admin, a cut-off, roll (a credential changed by who may not make it, a day of failing)
  queued?: true; // a run …/run queued that hasn't pushed yet
};
type NewSync = { environment: string; path?: string; kind: string; target: Record<string, unknown>; keys?: string[]; prefix?: string; template?: string; keep_removed?: boolean };
type SyncKind = { kind: string; label: string; values: boolean; signed: boolean; certificate: boolean; fields: { name: string; label: string; required: boolean; placeholder: string }[] }; // certificate: keys names one managed pki key
type AuditEntry = { id: number; seq?: number; hash?: string; at: number; actor: string; as_operator?: boolean; action: string; environment: string | null; path: string | null; keys: string[]; summary: string; ip: string | null; approval?: Approval; digest?: string };
type AuditVerification = { ok: boolean; from: number | null; through: number | null; signed_at: number | null; head: number | null; rows: number; digests: number; unchained: number; broken: { seq?: number; reason: string; detail: string } | null; legacy?: { signer: "issuer key"; digests: number; through: number }; pulled?: { kid: string; pulled_at: number; digests: number; first: number; last: number; countersigned: number | null }[] }; // digests: the ones that vouch (digest key and legacy); pulled: digests on pulled keys, countersigned by the next good digest's own row, or null (a `pulled` break)
// The approval that let the request through roll-access's gate (docs/permissions.md, "What a
// product is told about an approval"): an `ask` approved (no `until`), or a rule an approval
// remembered for a while (`until`: when it lapses). CSV exports carry `approval` and `approved_by`
// (the approvers joined with ", ").
type Approval = { id: string; by?: string[]; until?: number }; // by: who approved, in order
```

## Tables

```sql
projects(project_id PK, dek TEXT, seq INTEGER, created_at, dek_rotated_at, rekey_since, rekey_claim,
         rekey_claimed_at, rekey_cursor)  -- dek: the sealed data key (v1:) or key ring (v2:);
         -- rekey_*: while older data keys are held: since when, the node re-encrypting, where it is
environments(id PK, project_id, slug, name, position, kind, base_id, labels, expires_at,
             protected, approvals, approvers, created_at, UNIQUE(project_id, slug))
folders(env_id, path, created_at, PRIMARY KEY (env_id, path))
imports(env_id, path, position, from_env_id, from_path, PRIMARY KEY (env_id, path, position))
secrets(id PK, project_id, env_id, path, key, owner, version, value BLOB, fp, comment, tags, link,
        link_state, refs, updated_at, updated_by, UNIQUE(env_id, path, key, owner))  -- refs: the references' names, so listings decrypt nothing
versions(secret_id, version, seq, env_id, path, key, owner, op, value BLOB, fp, comment, tags, link,
         at, by, PRIMARY KEY (secret_id, version))
changes(project_id, seq, env_id, path, kind, message, by, at, keys, PRIMARY KEY (project_id, seq))
requests(id PK, project_id, env_id, path, message, by, at, state, ops BLOB, items, reviews, applied_seq, action, credential, outcome)  -- credential: a leak rotation's leaked one; outcome: "already rotated (…)"
leases(id PK, project_id, env_id, key, path, kind, link, handle, consumer, issued_at, expires_at,
       revoked_at)
key_hosts(secret_id PK, project_id, binding, set_by, set_at)  -- binding: Hosts as JSON
placeholders(id PK, hash UNIQUE, project_id, env_id, path, key, secret_id, consumer, issued_by, maker, resource,
       untrusted, issued_at, expires_at, revoked_at)  -- hash: SHA-256 of the rlph_ placeholder; resource: {kind, ref}
tokens(id PK, project_id, name, hash UNIQUE, prefix, environments, paths, actions, expires_at,
       created_at, created_by, last_used_at, revoked_at, identity)  -- identity: a login's
identities(id PK, project_id, name, issuer, audience, subject, claims, environments, paths,
       actions, ttl_minutes, created_at, created_by, last_used_at, last_subject)
audit(id INTEGER PK, project_id, at, actor, action, env_id, path, keys, summary, ip, approval,
      seq, hash, digest, event, event_data, taken_by, personal_of, as_operator)  -- UNIQUE (project_id, seq); digest: an audit.digest row's JWS; event: the feed's kind ("Events");
      -- as_operator: 1 on an admin account's row (its actor is the person); in the chain (v2)
      -- taken_by: on a backup's or a verify's row from an admin's session from before the actor named the person (it said `operator`); read, no longer written; outside the chain and every export
      -- personal_of: on the row of a personal value's write, its person (`usr_…`): the reads answer the row to them and the operator token only; outside the chain and every export
audit_heads(project_id PK, seq, hash, at, digest_seq, digest_at, start_seq, mac)  -- mac: HMAC under ROLL_SECRET_KEY
event_marks(project_id, mark, at, PRIMARY KEY (project_id, mark))  -- events written once a day
notifications(id PK, project_id, user_id, kinds, environment, channel, install, target, cursor, state,
      error, error_at, tries, running_until, retry_at, delivered, delivered_at, created_at, due_at)
      -- a person's own subscription to the feed ("Being told"); cursor: the feed's next, as answered;
      -- due_at: when it was last taken or retries, a pass takes the oldest first (index on active rows)
audit_keys(kid PK, sealed_dek, private BLOB, x, legacy, created_at, retired_at, pulled_at)
      -- the digest key (Ed25519): private sealed with kid + legacy as AAD, wiped when pulled;
      -- legacy: issuer kids whose RS256 digests from before it count
syncs(id PK, project_id, env_id, path, kind, target, keys, prefix, secret BLOB, status, error,
      last_digest, state, last_synced_at, running_until, retry_at, checked_at, created_at, created_by,
      remote_id, cred_pins, failures, failing_since, forced)
      -- secret: the sealed signing secret; state: {name: stamp} of what was pushed (no values);
      -- remote_id: what a certificate kind's target calls what it pushed (an ARN, an id);
      -- cred_pins: {key: "<secret id>:<version>"} of the credentials it pushes with; failures,
      -- failing_since: its failed pushes in a row (backoff, the pause); forced: a queued …/run
value_requests(id PK, project_id, env_id, path, keys, note, public_key, seal_key BLOB, answers_left,
      created_by, created_at, expires_at, answered_at, cancelled_at, outcome)
      -- seal_key: the request's X25519 secret key, sealed with the data key; NULL once it closes
validity(project_id, fingerprint, kind, result, account, checked_at, why, claimed_at,
      PRIMARY KEY (project_id, fingerprint))  -- validity checks' answers; result NULL while claimed
intercept_cas(id PK, consumer, serial, hosts, projects, issued_at, expires_at, revoked_at,
      revoked_why)  -- interception CAs (never their keys); gone a day after they expire
```

`owner` is `''` for a shared secret and the person (`usr_…`) for a personal one (`operator` on
a row from before personal values were people's: nobody's, "Secrets"). A deleted secret keeps its
row with `op = 'delete'` in `versions` and is removed from `secrets`, so `(env, path, key, owner)` is
free again and its history stays readable by key.

## Metrics

rolld's access metrics count roll secrets as its own product (`product: secrets`: `Latency`,
`Requests`, `Http5xx`), and a line a minute (JSON logs, CloudWatch's Embedded Metric Format, beside
the cluster's) carries what roll secrets did since the last one and how it stands, by `service`
and `product`. Numbers only: never a value, a key's name or a project.

| Metric | What |
| --- | --- |
| `SecretsReads` | Reads of values: a folder read or resolved, or a key revealed (people, tokens, runtimes) |
| `SecretsDynamicIssued` | Dynamic credentials issued (a lease each) |
| `SecretsLeasesRevoked`, `SecretsRevokeFailures` | Leases ended, and revocations a product refused (retried) |
| `SecretsSyncsPushed`, `SecretsSyncFailures` | Sync pushes that worked and that failed |
| `SecretsRotations`, `SecretsRotationFailures` | Scheduled rotations that worked and that failed |
| `SecretsKmsRefusals` | A customer's KMS refusing to open a project's data key |
| `SecretsMemberRechecks` | Projects checked again because a member lost rights there (removed, demoted, offboarded): an offboarding checks only the projects holding what the person made and their memberships' |
| `SecretsLeasesLive`, `SecretsSyncsFailing`, `SecretsRotationsFailing` | Gauges: leases not ended, syncs whose last push failed, credentials whose last rotation failed |

Each node counts what it did, so sum the counters across nodes. The gauges read the store every
node shares, so every node reports the same number: read them with `Maximum`, never `Sum`.

Alarms worth setting: `SecretsKmsRefusals` above zero (a customer's key policy changed),
`SecretsRevokeFailures` and `SecretsRotationsFailing` staying above zero (health names them),
`SecretsSyncsFailing` rising.

## Performance

`cargo run -p roll-secrets --release --example bench -- 9000` times the hot paths on one
environment of 9,000 keys plus 900 references, on SQLite or, with `ROLL_CODE_TEST_DATABASE`, on
Postgres. Measured 2026-11-18 on ai-server, pinned to 12 CPUs (`taskset -c 0-5,18-23`): the
medians of three runs each, before (the code as of `42a3bbe1b`) and after the polling path's cache,
alternated, under load averages of 27 to 73. A poll is 100 calls; its p95 is in brackets.

| | SQLite before | SQLite after | Postgres before | Postgres after |
| --- | --- | --- | --- | --- |
| a 304 (`If-None-Match`, unchanged) | 99 ms (144) | 0.1 ms (0.1) | 169 ms (241) | 3.0 ms (13) |
| `…/digest`, unchanged | 108 ms (138) | 0.1 ms (0.1) | 157 ms (213) | 2.5 ms (7) |
| the first digest after a change | 108 ms | 71 ms (88) | 157 ms | 98 ms* |
| one change of 9,900 keys | 483 ms | 506 ms | 12.1 s | 11.7 s |
| one key's change | 13 ms | 8 ms | 12 ms | 10 ms |
| grid (every standard environment) | 88 ms | 91 ms | 117 ms | 111 ms* |
| list | 51 ms | 53 ms | 76 ms | 61 ms* |
| values, resolved | 166 ms | 170 ms | 232 ms | 210 ms* |
| insights | 54 ms | 56 ms | 66 ms | 65 ms* |
| compare | 73 ms | 79 ms | 104 ms | 96 ms* |
| health (the whole project) | 64 ms | 59 ms | 82 ms | 78 ms* |

\* Postgres's last two rounds after the change ran under loads of 70 and above, and the paths the
change doesn't touch then took up to 4× as long in both builds. Those rows give the run without the
digest cache but with its narrower read (the same code for them), alternated in the same session.
The test database had 4,650 leftover test schemas, which slows every run a little more than the last.

At 1,000 pods polling every 30 s (~33 calls a second) a folder that didn't change cost about 5.6
cores on Postgres (3.3 on SQLite) to answer 304s; now it costs about 0.1. A digest is computed
once after each change and then reused (`Secrets::digest_of`, read.rs):
- **Narrower and once.** A digest reads only the columns that go into its hash, and reads each
  folder once: a reference into the folder being digested finds its target in rows already read
  (when the caller may read every import and base exactly as it may reveal them). Those two changes
  alone halve the first digest (and were the 304's cost before the cache: 62 ms on SQLite, 71 ms on
  Postgres).
- **Reused while the database says nothing changed.** Each node keeps a folder's digest by
  project, environment, folder, principal and whether the caller is untrusted. It reuses the digest
  only while one read of the database answers the same: the project's change number (every write
  of a stored value takes one in its own transaction), its environments, imports and required
  keys, and the change number and share of any folder another project shares into it. A write on
  any node moves it at once, and no node's memory decides whether a folder changed. A node keeps
  at most 10,000 digests, and at most 500 for one principal: past either, the least recently used
  goes (the principal's own first), so one reader cycling through many folders only ever pushes
  out its own, never another poller's.
- **Only for the same answers.** It records every permission the digest asked of the caller (an
  import's environment, a reference's folder) with its answer, and is reused only when the caller
  gets the same answers now. Each live link is checked as before: its generation (`source_changed`)
  is read again, and its value's fingerprint is read the same way, at most 10 s old. A digest
  where anything failed to read is never kept.
- **Computed once for every reader with the same answers.** After a change, a rollout's pods
  (each its own principal) would each compute the same digest. A node offers each folder's digests
  of its newest state to its other readers: by project, environment, folder, whether the caller is
  untrusted, and the person, where the caller is one (their own values are in it). A reader takes
  one only where it gets the same answers to every permission the digest asked and passes every
  freeze it read past, as the same reader's own reuse does; otherwise it computes its own (up to 8
  answer sets per folder). While none of the new state is kept, the folder's readers on that node
  wait for the one computing it rather than all computing it. Nothing is shared between nodes,
  and values never are: each reader still reads, and is audited for, its own.
  `readers_share_a_folders_first_digest_only_with_the_same_permissions` (`tests/api.rs`) has
  readers with different permissions compute in either order after a change: each gets its own
  digest.

**Home's Health.** `GET /v1/secrets/findings` (Home, `roll secrets health --all`) asks the Health
of every project the caller may read: an operator's is every project on the server. Each node keeps
a project's Health as worked out with every right (`health::HealthCache`), never one caller's
answer. Each finding carries what a caller needs to be told of it (read on its folder, its
environment or the whole project, admin, reveal for a weak value or a public key's kind, whether
they see decoys), and each request keeps what its caller may see, then names owners and dismissals
and sorts. Where a view decided (a required key an import or the base supplies, a sensitive key a
sync's target holds), a caller whose view isn't the operator's (a rule on some environments,
folders or keys, an untrusted consumer) gets it worked out again from their own view. A kept Health
is reused while the project's change number and audit head stand still (every write moves the
first; reads of values, leaks, dismissals, a decoy's use and settings each write an audit row), and
for at most a minute, for what writes no row of the project (the clock, members, other products'
rights, roll's policy). The daily reminders work Health out afresh. A node keeps at most 200,000
findings across projects; past that the least recently used go. `missing` takes each folder's view once, however many required keys it has.
Measured 2026-12-06 on ai-server with a throwaway test (not kept) on SQLite, a debug build: 200
projects of 20 keys and two required keys each (1,000 findings), the operator's Home asked six
times in a row, before (`b0d66ad0b`) and after.

| | before | after |
| --- | --- | --- |
| the first load | 1.23 s | 0.60 s |
| each load after it (median of five) | 1.23 s | 7.9 ms |

The first load halves because `missing` stopped taking a view per key. The ones after it are a
read of every project's change number and audit head, then each caller's filter.

`… --example bench -- stampede 100,1000` has that many identities hold one folder's digest (9,900
keys), then changes one key and times every identity's conditional read (a miss: the first
digest after the change) and then its read (`digest=1`, as `roll run --watch` asks), 64 at a
time, with rolld's pool for secrets on Postgres (4 connections). Measured 2026-11-22 on ai-server,
pinned to 12 CPUs (`taskset -c 12-17,30-35`, the database on 6-11,24-29), three runs each,
SQLite and Postgres alternated, under load averages of 37 to 103: the medians for 1,000
identities, CPU-seconds of rolld plus the database, wall in brackets (no run had an error: every
identity got the new digest and values).

| | before | after |
| --- | --- | --- |
| SQLite, first digest after the change | 74.6 s (16.2 s) | 0.4 s (0.1 s) |
| SQLite, each identity's read | 213 s (42 s) | 194 s (34 s) |
| Postgres, first digest after the change | 45.8 + 26.8 s (15.4 s) | 0.7 + 1.1 s (0.6 s) |
| Postgres, each identity's read | 159 + 58 s (43 s) | 137 + 49 s (28 s) |

Before, the first digest cost 70–78 ms of CPU per identity at 100 identities as at 1,000, so the
rotation of one key under 1,000 pods cost about 75 CPU-seconds before anyone read a value. Both
ran on about 4.7 of the 12 cores: a digest is computed inside a database read, and the 4 SQLite
readers or 4 Postgres connections bound it. Now it is one computation per node and answer set.
What's left is each identity's read of its own values (182–233 ms each across all runs; the read
didn't change, and the after runs ran under lower load), on 5.5–7 cores: it is bound by the same
4 connections, and it is per reader by design. A watcher's read after a change is now a delta of
7–18 ms ("Delta reads").

`tests/nodes.rs` (`a_digest_one_node_keeps_moves_at_once_with_what_another_node_changes`) keeps
a digest on one node and changes things on another: a write, an import, a write to the imported
folder, roll rotating a live link's credential (though the first node read the product's answer a
moment before). It also changes what the same caller may read. Each one moves the digest at once.
`links_read_live_values_issue_managed_credentials_rotate_and_lease_dynamic_ones` (`tests/api.rs`)
still covers 304s, and a product changing its own password.

Every lookup by key inside a request is a hash map (a grid of ~11k keys over 5 environments took
3.07 s before that, 0.43 s after, on a debug build).

### Data key rotation

`cargo run -p roll-secrets --release --example bench -- rekey 10000 5` writes 10,000 fake keys
five times (50,000 versions plus 10,000 current values), rotates the project's data key, and runs
the sweeper's re-encryption step until the older key is destroyed. Measured once on 2026-12-07 on
ai-server, SQLite, release, under load averages of 37 to 55:

| | |
| --- | --- |
| the rotation (`POST …/kms/rotate-data-key`) | 168 ms |
| a pass of 20,000 rows (read, re-encrypted, written back 500 to a write) | 300–379 ms |
| passes 4–7: the last row, then the round that finds every row under the new key and destroys the older one | 418, 118, 55 and 11 ms |
| all 60,000 rows, to the older key destroyed | 2.75 s in 7 passes (46 µs a row) |

At rolld's sweep every 30 s, that project is done in about three and a half minutes, plus the
10 minutes' grace before the older key goes. A row costs a decryption and an encryption of its
value and a compare-and-swap; versions are read in their `(project_id, seq)` index's order, so a
pass doesn't sort the project's history. The round that only checks reads every row again and
decrypts it once with the current key (a row whose bytes merely start like the current key's id
must still open with it).

### Delta reads

After one key changes, each watcher used to read the whole folder again: at 1,000 pods on a
9,900-key folder that was the 137–213 CPU-seconds above, per change. A watcher (`roll run
--watch`, every runtime client's watch and cache) now keeps its last answer with each key's **stamp** and,
when the digest moves, asks `POST …/values/delta` for what changed since it, sending back the
digest, the basis and the stamps it holds.

- **A stamp per key, from rows.** A digest's computation (once per node and answer set, as above)
  also works out each key's stamp: a hash of its line in the digest (row id, version, source
  environment, link, a live link's generation and keyed value fingerprint) and, in order, each of
  its references' stamps or why one reaches nothing (no access, nothing there). Every write moves
  a key's version, so a stamp moves whenever the value a read answers for the key would. It's
  never derived from a stored value. A node keeps at most 2,000,000 keys' stamps; past that a
  digest keeps none.
- **The client says what it holds.** The server remembers no watcher's state. It compares the
  claimed stamps with its own in memory, then reads, decrypts and resolves only the keys whose
  stamp differs (each by key, a few indexed rows, references by key too; the folder once past 64)
  and every live link's (read again, as a full read would). Names the client holds that the folder
  no longer answers come back in `removed`. The claim is checked for shape (keys that are keys,
  16-hex stamps) and bounded by its bytes (4 MiB). A claimed stamp only ever withholds a value
  from its own caller.
- **The full set whenever it isn't provably exact.** The **basis** is what the answer depends on
  beyond the rows: every permission the digest asked and freeze it read past, with their answers
  (an import's or a base's environment, a reference's folder as reading and as revealing),
  whose own values it holds, whether the caller is untrusted or a runtime, the folder's required
  and typed keys, and the freezes of the project and what it imports. A different basis gets the
  full set. So does a folder whose stamps couldn't be worked out: a followed key (a preview's
  branched resource), a reference cycle or a chain past 8, a referenced folder whose import a
  caller may read but not reveal, anything that failed to read. A folder holding a dynamic
  credential gets the full set, so a read still issues a fresh one as before (with
  `dynamic=false` such keys are left out and named, as in `…/values`). A client holding an answer
  with problems sends nothing, and gets the full set.
- **Audited as reads.** A delta is `secrets.export` by the caller, naming only the keys it
  returned; a claim that matches the folder as it is (nothing changed) writes the one
  `secrets.revalidate` row a day a 304 does. It counts against the read quota as a read.
  Untrusted callers read as they do for `…/values` (no protected environment).

Where a full read's time went, one identity at a time on the bench's folder (main at `5c35bb7cb`,
release, wall per identity, SQLite / Postgres): reading the folder's rows 60 / 56 ms; decrypting and
resolving 9,900 values 102 / 101 ms, which includes reading the folder a second time for its
references; problems for required and typed keys 36 / 30 ms; the audit row naming 9,900 keys
20 / 4 ms; and over HTTP, the JSON 11 / 8 ms. Every part grows with the folder, so a delta touches
only the keys that changed.

The stampede bench (above) now also has every identity hold its answer's stamps and, after the
change, times each one's delta read (it gets the changed key and the one that references it).
Measured 2026-11-22 on ai-server as above (pinned to 12 CPUs, the database on 6 others, rolld's 4
connections on Postgres), three rounds of main and this change alternated, SQLite and Postgres,
under load averages of 44 to 90. Medians for 1,000 identities, CPU-seconds of rolld plus the
database, wall in brackets; no run had an error.

| | each identity's full read (main) | each identity's delta read |
| --- | --- | --- |
| SQLite | 216 s (58 s) | 7.7 s (1.3 s) |
| Postgres | 158 + 56 s (41 s) | 11.2 + 3.7 s (3.7 s) |

That's 205–219 ms of CPU per identity down to 7–18 ms, across all runs. The first digest after the
change, which now also works out the stamps, cost the same as before: 0.3 s on SQLite and 0.6–0.8
+ 0.9–1.0 s on Postgres, for all 1,000.

`a_watchers_delta_returns_what_changed_and_is_audited` (`tests/api.rs`, a permission change since
the answer held too) and
`roll_run_watch_restarts_on_a_write_waits_out_failures_and_passes_sigterm_on`
(`roll-cli/tests/secrets.rs`) cover it, and each runtime client has a watch test against its own
fake rolld that reads a one-key change through the route and falls back to a full read on a 404
(an older rolld).

### Large changes

An `.env` import, a move-in (`roll secrets import …`) or a promote of a big folder is one change
of thousands of keys. A change used to cost five statements per key, each its own round trip:
the key's row, a deleted key's old id, the new row, its folders, its version. On Postgres that was
about 1.2 ms per key, and only about 1.6 s of a 9,900-key change's 11 s was the server executing
statements (`pg_stat_statements`); the rest was waiting on round trips. Now `write::apply` reads
every key's row and old id in lookups of up to 512 keys per folder, works out each key's version as
before (the value sealed with the project's data key, bound to its project, id and version), then
writes all the rows in one `execute_pipeline` inside the same transaction. On Postgres each
statement carries up to 128 rows (2,432 parameters; the limit is 65,535), so the whole change is
one round trip. An existing key's row is updated in place (`ON CONFLICT (id) DO UPDATE`). The
audit chain still gets the one row per change it got before.

SQLite runs in process, so a statement costs it no round trip. A statement that writes several rows
inside a transaction needs a statement journal, which goes to a temporary file past 64 KiB, so
SQLite keeps one row per statement. A first version wrote 128 rows per statement there too: its CPU
time stayed the same, but its system time went from 0.06–0.10 s to 0.25–0.40 s for the bench's two
changes, and the 9,900-key rewrite took about twice as long.

`cargo run -p roll-secrets --release --example bench -- big 1000,9900` measures this. It writes one
change of new keys into a fresh project, then one change of new values for all of them, and on
Postgres with `pg_stat_statements` loaded it also counts the statements. Measured on 2026-11-20 on
ai-server (release, Postgres 18 in Docker with `max_connections=500`): two alternated pairs under
load averages of 20 to 26. Before is main at `d04cc26d4`, which already has #281 and #475. Each
cell gives both runs.

| one change of | SQLite before | SQLite after | Postgres before | Postgres after | Postgres statements |
| --- | --- | --- | --- | --- | --- |
| 1,000 new keys | 45, 23 ms | 42, 19 ms | 1.28, 1.20 s | 146, 161 ms | 5,029 → 62 |
| 1,000 new values | 39, 35 ms | 39, 40 ms | 1.06, 0.97 s | 129, 121 ms | 4,022 → 58 |
| 9,900 new keys | 304, 314 ms | 260, 195 ms | 12.0, 10.9 s | 1.15, 1.09 s | 49,529 → 236 |
| 9,900 new values | 336, 236 ms | 419, 257 ms | 9.9, 9.9 s | 1.18, 1.02 s | 39,622 → 285 |

On SQLite the two builds are within each other's noise: over three more alternated runs of the
9,900-key bench, user CPU was 0.55–0.64 s and system 0.05–0.11 s for both. On Postgres, what's left
is mostly the server inserting rows: the 77 inserts into `secrets` (four indexes) take 0.51–0.66 s
of server time, and those into `versions` 0.23–0.31 s.
`a_change_of_thousands_of_keys_keeps_every_version_and_the_audit_chain` (`tests/api.rs`) covers a
3,000-key import and a change that rewrites, deletes and adds a thousand keys each, on both
databases.

**A placeholder's swap** (`Secrets::substitute`, what roll's egress proxy calls per outgoing
request) reads only the one key: the folder's view takes a key (`view_in`'s `only`), so each
folder on the way (its own, its imports, its base) is one indexed lookup instead of all 9,900
rows. The same bench, 1,000 swaps a run on SQLite, measured 2026-11-20 (two runs each):

| | before (`2cd7276fb`) | after |
| --- | --- | --- |
| p50 | 45–69 ms | 0.08 ms |
| p99 | 70–89 ms | 0.10–0.18 ms |

Loads were 49 before and 18 after, but the paths the change doesn't touch (grid, list, values,
insights, compare) moved by ±30% between the two runs, against about 600× for the swap. Nothing
is cached: the placeholder's row, the binding and the caller (and its maker) are read on every
swap, so a revocation, a cut-off or a person losing the project stops the next request. A cache
under the digest's invalidation would miss those (a token revoked in roll-access, a person's
account, moves no project change number), and at 0.08 ms there's nothing left for it to save.
The bench's consumer is an in-process one whose maker is the operator; a token or person maker
adds roll-access's grant lookup or the accounts' and workspace's.
