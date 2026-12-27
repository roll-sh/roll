# roll secrets for Go

A client for roll secrets (docs/secrets.md, "Consumption"), with the same surface as
`@roll/secrets`: an environment's values, the runtime resolve (sealed to a key only this
process holds, if asked), the digest that moves when the values would, a watch that
follows it and renews dynamic leases, one key's record and stored value, and one key's
writes. Standard library only.

## Install

```sh
go get github.com/roll-sh/roll/sdk/go/secrets@main
```

## Use

```go
// ROLL_API_URL and ROLL_TOKEN (a roll token with a rule on the project; a person's own
// sign-in, `roll login`'s, also reads their personal overrides), or ROLL_IDENTITY
// for a workload identity's login with the workload's own OIDC token (GitHub Actions,
// ROLL_OIDC_TOKEN or ROLL_OIDC_TOKEN_FILE) or, on AWS, its own IAM role (a signed
// GetCallerIdentity; docs/secrets.md, "AWS IAM"): no long-lived token in CI.
c, err := secrets.FromEnv(ctx)

v, err := c.Values(ctx, "production", "")          // v.Values["DATABASE_URL"]
// v.Plain: linked keys a log may show (a host, a port); v.Sensitive: never show them.

// As text: dotenv, shell, json, yaml, docker or kubernetes; Unresolved leaves references as written.
env, err := c.Export(ctx, "production", "", "dotenv", secrets.Unresolved())

// What a running service gets, sealed to a key only this process holds.
key, _ := secrets.GenerateKey() // secrets.KeyOptions{P256: true} for a FIPS build of rolld
v, err = c.ResolveSealed(ctx, "production", "", "app:web", key)

// Reload when the environment changes; each dynamic credential's lease is renewed at two thirds
// of the life it has left (a failed renewal tried again well before it ends), and with
// RevokeOnStop the leases a change replaced, then the last ones when ctx ends, are revoked
// (docs/secrets.md, "Renewing leases").
err = c.Watch(ctx, "production", secrets.Watch{OnChange: func(v *secrets.Values) error { return reload(v.Values) }, RevokeOnStop: true})
// A TOTP key's one-time code (docs/secrets.md, "TOTP keys"), or one from a seed already resolved.
otp, err := c.TOTP(ctx, "production", "", "REGISTRY_TOTP")   // otp.Code, otp.ExpiresAt
otp, err = secrets.TOTPAt(v.Values["REGISTRY_TOTP"], time.Now())

// An encryption key (docs/secrets.md, "Encryption keys"): the key stays in roll.
cards := c.Transit("cards")
ct, err := cards.Encrypt(ctx, []byte(cardNumber), "order:42")
// Read per request? Keep answers 30 s, then ask for what changed since (`…/values/delta`:
// nothing while unchanged, only the changed keys after a change), at most 100 folders.
c.CacheTTL, c.CacheSize = 30*time.Second, 100

// An OIDC token that changes (a rotated file, one a cloud mints): asked for at each login.
c, err = secrets.LoginFunc(ctx, api, "idn_…", func(ctx context.Context) (string, error) { return mint(ctx) })

// A change that doesn't resolve (a link down for a moment) keeps the running values and is read
// again after a backoff until it resolves.
err = c.Watch(ctx, "production", secrets.Watch{OnChange: func(v *secrets.Values) error {
	return reload(v.Values)
}})

// Nothing here renews a lease? Issue no dynamic credential: those keys are left out and
// named in v.Dynamic, and the answer can be kept by CacheTTL.
v, err = c.Values(ctx, "production", "", secrets.WithoutDynamic())

// One key's writes. Set replaces a link the key had; Delete of a key that isn't there is
// Deleted false. A protected environment, or a folder that needs approval, is an *Error with
// Code "approval_required" (open a change request instead). Errors never hold the value, and
// both drop what CacheTTL kept.
w, err := c.Set(ctx, "staging", "/api", "FEATURE_FLAGS", "beta", secrets.SetOptions{})
d, err := c.Delete(ctx, "staging", "/api", "OLD_KEY") // d.Deleted

// One key's reads, for a tool that writes only what differs. Secret is the key's record
// without its value (Version, Comment, LinkKind, Source.Kind "own", "base" or "import"), nil
// when the folder has no such key. StoredValue is the value as stored, references unresolved:
// a reveal, audited and never kept by CacheTTL, and no error holds it.
s, err := c.Secret(ctx, "staging", "/api", "FEATURE_FLAGS")
stored, err := c.StoredValue(ctx, "staging", "/api", "FEATURE_FLAGS")

// A workload identity's login with a token source called for a fresh OIDC token at each
// login (FromEnv uses secrets.OIDCTokenFromEnv).
c, err = secrets.LoginWithIdentity(ctx, api, "idn_…", func(ctx context.Context) (string, error) {
	b, err := os.ReadFile(tokenFile)
	return string(b), err
})
// Options for the login and every renewal: its HTTP client, and a plain http:// API on another
// machine (a network you trust).
c, err = secrets.Login(ctx, api, "idn_…", oidc, secrets.LoginHTTP(h), secrets.LoginInsecureHTTP())
```

A body cut short is an `*Error` with the code `io` (a read is tried again), one over 16 MiB
`too_large`.

A sealed resolve's key is X25519 (`roll-seal-v1`) unless `GenerateKey(secrets.KeyOptions{P256: true})`
makes a P-256 one (`roll-seal-v2-p256`), which a FIPS build of rolld needs (it refuses X25519);
`Open` opens either box, each only with a key of its curve (docs/secrets.md, "Sealed boxes"). A
saved P-256 key comes back with `ecdh.P256().NewPrivateKey`.

Across regions, a client reads its own writes: it keeps the newest `X-Roll-Seq` an answer carried
and sends it back as `X-Roll-Min-Seq`, so a read region never answers older than what this client
wrote or read (docs/secrets/multi-region.md, 4.8).

Tests: `go test -race ./...` here (CI's `sdk-go` job), or without Go installed:
`docker run --rm -v "$PWD":/src -w /src golang:1.24-bookworm go test -race ./...`.
