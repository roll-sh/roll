# roll secrets for .NET

A client for roll secrets (docs/secrets.md, "Consumption"), with the same surface as
`@roll/secrets`, `sdk/go/secrets` and `sdk/java/secrets`: an environment's values, the runtime
resolve (sealed to a key only this process holds, if asked), the digest that moves when the values
would, a watch that follows it and renews dynamic leases, one key's record, stored value, TOTP code
and writes, and encryption keys (transit). .NET 8 and the base class library
only (`System.Net.Http`, `System.Text.Json`, `System.Security.Cryptography`; X25519, which .NET
lacks, is the library's own, checked against RFC 7748).

## Install

The package isn't published yet. Install it from this repository:

```sh
git clone --depth 1 https://github.com/roll-sh/roll
cd your-app && dotnet add reference ../roll/sdk/dotnet/secrets/src/Roll.Secrets/Roll.Secrets.csproj
```

For `AddRollSecrets`, reference `Roll.Secrets.Configuration/Roll.Secrets.Configuration.csproj` beside it.

## Use

```csharp
using Roll.Secrets;

// ROLL_API_URL and ROLL_TOKEN (a roll token with a rule on the project), or ROLL_IDENTITY for a
// workload identity's login with the workload's own OIDC token (GitHub Actions, ROLL_OIDC_TOKEN
// or ROLL_OIDC_TOKEN_FILE): no long-lived token in CI. ROLL_PROJECT when the token doesn't say.
using var c = new RollSecretsClient();
// Or explicitly: new RollSecretsClient(new RollSecretsOptions { Api = url, Token = token, Project = "prj_…" })
// Or a workload identity with an OIDC token from anywhere, asked afresh at each login:
//   await RollSecretsClient.LoginWithIdentityAsync(url, "idn_…", ct => Oidc.TokenFromEnvAsync(url, ct: ct))

var v = await c.ValuesAsync("production");          // v["DATABASE_URL"]; v.Problems
var one = await c.GetAsync("production", "/billing", "STRIPE_KEY");

// No dynamic credential issued (a reader that can't renew a lease; such an answer can be cached),
// references as written, or an export's text (dotenv, shell, json, yaml, docker, kubernetes).
v = await c.ValuesAsync("production", new ValuesOptions { Path = "/web", Dynamic = false });
v = await c.ValuesAsync("production", new ValuesOptions { Resolve = false });
string dotenv = await c.ExportAsync("production", "dotenv");

// One key: its record (no value; null when there's none), its value as stored, a TOTP code, writes.
SecretInfo? info = await c.SecretAsync("production", "/billing", "STRIPE_KEY");  // Version, LinkKind, Source…
string stored = await c.StoredValueAsync("production", "/billing", "STRIPE_KEY"); // a reveal, never cached
Totp code = await c.TotpAsync("production", "", "REGISTRY_TOTP");                // or Totp.At(seed) locally
Written w = await c.SetAsync("production", "/billing", "PLAN", "pro", comment: "made up");
DeleteResult d = await c.DeleteAsync("production", "/billing", "PLAN");          // d.Deleted false: it wasn't there

// What a running service gets, sealed to a key only this process holds.
using var key = SealKey.Generate(); // Generate(p256: true): P-256, for a FIPS build of rolld
v = await c.ResolveSealedAsync("production", "", "app:web", key);

// Reload when the environment changes (a long poll: within a second or two); each dynamic
// credential's lease is renewed at two thirds of the life it has left (a failed renewal tried
// again well before it ends), and RevokeOnStop = true revokes the leases a change replaced, then
// the last ones when it's disposed (docs/secrets.md, "Renewing leases"). Disposing it stops it. A change that doesn't resolve
// (a link down for a moment) keeps the running values and is read again after a backoff.
await using var w = c.Watch("production", new WatchOptions
{
    OnChange = vals => Reload(vals.Values),
    OnError = e => log.LogWarning("{Message}", e.Message),
});

// Read per request? Keep answers 30 s, then ask for what changed since (`…/values/delta`:
// nothing while unchanged, only the changed keys after a change). A watch reads changes the same way.
using var cached = new RollSecretsClient(new RollSecretsOptions { CacheTtl = TimeSpan.FromSeconds(30) });

// An encryption key (docs/secrets.md, "Encryption keys"): the key stays in roll.
var cards = c.Transit("cards");
var ct = await cards.EncryptAsync(cardNumber, $"order:{id}");   // roll:v1:…, bound to the context
var number = await cards.DecryptStringAsync(ct, $"order:{id}"); // audited, as a reveal
var index = await cards.HmacAsync(email);                       // a lookup column over encrypted emails
```

`Transit(name)` takes bytes (`ReadOnlyMemory<byte>`) or text (sent as UTF-8) for
`EncryptAsync(data, context)`, `SignAsync(data)`, `VerifyAsync(data, signature)` and
`HmacAsync(data)`; `DecryptAsync(ciphertext, context)` answers bytes and `DecryptStringAsync` text.
Ciphertexts, signatures and HMACs name the key version that made them (`roll:v<n>:…`), so they keep
working after a rotation. Signatures are Ed25519 over the bytes as given: `PublicKeysAsync()` is
every version's public key (`Version`, `PublicKey` as base64, `Pem`, `Jwk`), for a service that
checks them without roll. A wrong context or a retired version is a 400, a key the token may not
use a 403. Making, rotating and retiring keys is `roll secrets transit`'s, not the client's.

Who the token is decides what values read: a roll token (`rlt_…`) with a rule on the project, a
workload identity's login, or the operator token read the shared values; only a person's own sign-in
(a connection they signed in themselves, `roll login`'s `rlo_…`) reads their personal overrides
(docs/secrets.md, "Secrets", Type). `SetAsync` and `DeleteAsync` act on the shared value.

`SecretValues` also names keys, never values: `Dynamic` (with `Dynamic = false`, left out),
`Linked` and `Links` (each linked key's resource kind and resource), `Plain` (linked keys whose field
isn't a credential, such as a host or a port: logs may show them), `Withheld` (sensitive keys left
out), `Sensitive` (sensitive keys included: never show them) and `Followed` (keys following what a
preview branched, left out). `SetAsync` drops every cached answer, also when it fails; a protected
environment is a 409 `approval_required`. `CacheSize` caps how many folders `CacheTtl` keeps (the one
read longest ago goes).

Errors are `RollSecretsException` (`Status`, `Code`: `forbidden`, `maker_unreachable`, `gone`,
`approval_required`, `unresolved`…; the message is roll's `error`, else `<status> <reason>`); neither they
nor `SecretValues.ToString()` (`Values{keys: […], problems: n, leases: n}`) hold a value (nor, for transit, a plaintext, ciphertext or signed
input, nor `Totp.ToString()` its code), and `RollSecretsOptions` is a class whose `ToString()`
doesn't print the token.

No request to roll follows a redirect: a 3xx is a `RollSecretsException` with the code `redirect`
(set the API's URL to where it points). The client's own `HttpClient` follows none. To send through
a proxy, client certificates or a handler of your own, pass `RollSecretsOptions.Handler`: the client
turns redirects off on the `SocketsHttpHandler` or `HttpClientHandler` at the end of its chain (one
that has already sent a request is refused), and doesn't dispose it. An `HttpClient` you pass in
`RollSecretsOptions.HttpClient` instead can't be changed from outside, so build it on a handler with
`AllowAutoRedirect = false` (an answer it got by following one is the same error, never read, but
the request went there). GitHub Actions' OIDC token is another service's and follows redirects as
before.

`DigestAsync(env, path)` reads the digest; `DigestSinceAsync(env, path, since, wait)` long-polls
it (`…/digest?since=&wait=`, at most 25 s) and answers as soon as it moves. A server without long
polls answers at once, and the watch then asks again every `WatchOptions.Every` (5 s).
`RenewAsync(lease)` keeps a dynamic credential; `RevokeAsync(lease)` ends it now.

## `IConfiguration`

`Roll.Secrets.Configuration` (it needs `Microsoft.Extensions.Configuration`, so it's a package of
its own) adds an environment as a configuration source; `__` in a key is the section separator, as
with environment variables (`DB__HOST` is `DB:HOST`):

```csharp
using Roll.Secrets.Configuration;

builder.Configuration.AddRollSecrets("production", s =>
{
    s.Path = "/web";          // a folder (default the root)
    s.ReloadOnChange = true;  // a watch: IOptionsMonitor sees changes
});
```

`s.Consumer` resolves as a consumer instead, `s.Client` takes `RollSecretsOptions` (default: the
environment), and `s.Optional` keeps a failed first load from stopping the app.

A sealed resolve's key is X25519 (`roll-seal-v1`) unless `SealKey.Generate(p256: true)` makes a
P-256 one (`roll-seal-v2-p256`, .NET's own ECDH), which a FIPS build of rolld needs (it refuses
X25519); `Open` opens either box, each only with a key of its curve (docs/secrets.md, "Sealed
boxes"). A saved P-256 key comes back with `SealKey.FromP256(scalar, publicKey)`, as Java's does.

Across regions, a client reads its own writes: it keeps the newest `X-Roll-Seq` an answer carried
and sends it back as `X-Roll-Min-Seq`, so a read region never answers older than what this client
wrote or read (docs/secrets/multi-region.md, 4.8).

Tests: `dotnet test` here (CI's `dotnet` job), or without .NET installed, `./dotnet-in-docker.sh test`
(the `mcr.microsoft.com/dotnet/sdk:8.0` image, NuGet's cache in `~/.cache/roll-secrets-nuget`;
`ROLL_DOTNET_NAME` names the container).
