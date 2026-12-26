# roll secrets for Java

A client for roll secrets (docs/secrets.md, "Consumption"), with the same surface as
`@roll/secrets` and `sdk/go/secrets`: an environment's values, the runtime resolve (sealed to a
key only this process holds, if asked), the digest that moves when the values would, a watch
that follows it and renews dynamic leases, one key's record, stored value and TOTP code, one
key's writes, and the project's encryption keys (transit). Java 17 and the JDK only
(`java.net.http`, `javax.crypto`).

## Install

The package isn't published yet. Install it from this repository:

```sh
git clone --depth 1 https://github.com/roll-sh/roll
mvn -f roll/sdk/java/secrets/pom.xml install -DskipTests
```

It's in your local Maven repository then, as `sh.roll:roll-secrets:0.1.0`.

## Use

The token is one of: a roll token (`rlt_…`) with a rule on the project, a workload identity's
login (`ROLL_IDENTITY`), the operator token, or a person's own sign-in (a connection they signed in
themselves, `roll login`'s `rlo_…`). Only that last one reads the person's personal overrides in
`values` (docs/secrets.md, "Secrets", Type); `set` and `delete` act on the shared value.

```java
import sh.roll.secrets.*;

// ROLL_API_URL and ROLL_TOKEN (a roll token with a rule on the project), or ROLL_IDENTITY for a
// workload identity's login with the workload's own OIDC token (GitHub Actions, ROLL_OIDC_TOKEN
// or ROLL_OIDC_TOKEN_FILE): no long-lived token in CI. ROLL_PROJECT when the token doesn't say.
RollSecrets c = RollSecrets.builder().build();
// Or explicitly: RollSecrets.builder().api(url).token(token).project("prj_…").build()

Values v = c.values("production", "");          // v.get("DATABASE_URL"); v.problems()
String one = c.get("production", "/billing", "STRIPE_KEY");
v.links(); v.plain(); v.sensitive(); v.withheld(); v.followed(); // names only: see below

// One key: its record (null when missing), its value as stored (references as written; a
// reveal, never cached), a TOTP key's code, and writes to the shared value.
SecretInfo info = c.secret("production", "/billing", "STRIPE_KEY"); // version, source, linkKind…
String raw = c.storedValue("production", "/billing", "DATABASE_URL");   // "${staging.DATABASE_URL}"
Totp code = c.totp("production", "", "ADMIN_OTP");                     // or Totp.at(seed, Instant.now())
Written w = c.set("production", "/billing", "FEATURE_FLAG", "on", "made up", "turn it on");
Deleted d = c.delete("production", "/billing", "OLD_KEY");               // d.deleted() false: wasn't there

// The values as a file (dotenv, shell, json, yaml, docker, kubernetes), or references as written.
String dotenv = c.export("production", "", "dotenv");
Values written = c.values("production", "", true, false);              // ?resolve=false

// What a running service gets, sealed to a key only this process holds.
SealKey key = SealKey.generate(); // SealKey.generate(true): P-256, for a FIPS build of rolld
v = c.resolveSealed("production", "", "app:web", key);

// Reload when the environment changes (a long poll: within a second or two); each dynamic
// credential's lease is renewed at two thirds of the life it has left (a failed renewal tried
// again well before it ends), and .revokeOnStop(true) revokes the leases a change replaced, then
// the last ones at close() (docs/secrets.md, "Renewing leases"). close() stops it. A change that doesn't resolve (a
// link down for a moment) keeps the running values and is read again after a backoff.
Watch w = c.watch("production", WatchOptions.of(vals -> reload(vals.values())).onError(e -> log.warn(e.getMessage())));

// Read per request? Keep answers 30 s, then ask for what changed since (`…/values/delta`:
// nothing while unchanged, only the changed keys after a change). A watch reads changes the same
// way. cacheSize caps the folders kept (the one read longest ago goes; 0, the default: no cap).
RollSecrets cached = RollSecrets.builder().cacheTtl(Duration.ofSeconds(30)).cacheSize(100).build();

// A workload identity with the OIDC token from somewhere else, asked again for each login.
RollSecrets ci = RollSecrets.builder().identity("idn_…").oidcToken(() -> RollSecrets.oidcTokenFromEnv(api)).build();

// An encryption key (docs/secrets.md, "Encryption keys"): the key stays in roll.
Transit cards = c.transit("cards");
String ct = cards.encrypt(cardNumber, "order:42");          // roll:v<n>:…; the context is bound in
byte[] plain = cards.decrypt(ct, "order:42");               // audited, as a reveal
String sig = cards.sign(body);                              // Ed25519; cards.verify(body, sig)
String index = cards.hmac(email);                           // HMAC-SHA256: a blind index
List<TransitPublicKey> pub = cards.publicKeys();            // each version's base64, PEM and JWK
```

`Values` lists: `linked` keys come from a link, `links` says what each links (the provider's
resource kind and the resource), `plain` are the linked keys that aren't credentials (a host, a
port: a log may show them), `withheld` are sensitive keys left out, `sensitive` are sensitive keys
included (a runtime's read: never show them), and `followed` are keys a preview's branched resource
sets. A list the answer didn't carry is empty.

Errors are `RollSecretsException` (`status()`, `code()`: `forbidden`, `maker_unreachable` (whoever
set up placeholders or chose a reference can't reveal there or sign in any more), `gone`,
`unresolved`, `approval_required`…; the message is the answer's `error`, else `HTTP <status>`:
Java's `HttpClient` has no reason phrase); neither
they nor `Values.toString()` hold a value, and a transit call's errors hold none of its
plaintext, ciphertext or input. Strings given to transit are sent as UTF-8; `byte[]` as is.

No request to roll follows a redirect: a 3xx is a `RollSecretsException` with the code `redirect`
(set the API's URL to where it points). An `httpClient` that follows redirects is copied with
`Redirect.NEVER`; yours is left as it is.

`digest(env, path)` reads the digest; `digestSince(env, path, since, wait)` long-polls it
(`…/digest?since=&wait=`, at most 25 s) and answers as soon as it moves. A server without long
polls answers at once, and the watch then asks again every `WatchOptions.every` (5 s).

A reader that won't renew leases asks for no dynamic credential: `values(env, path, false)`,
`resolve(env, path, consumer, false)` or `WatchOptions.dynamic(false)` (`dynamic=false`: those keys
are left out and named in `dynamic()`).

Spring Boot apps import an environment with one line instead (`spring.config.import=roll-secrets:production/api`):
see `sdk/java/secrets-spring`.

A sealed resolve's key is X25519 (`roll-seal-v1`) unless `SealKey.generate(true)` makes a P-256
one (`roll-seal-v2-p256`), which a FIPS build of rolld needs (it refuses X25519); `open` opens
either box, each only with a key of its curve (docs/secrets.md, "Sealed boxes"). A saved P-256 key
comes back with `SealKey.fromP256(scalar, publicKey)`: the JDK can't derive the public key, so it
is given and checked.

Across regions, a client reads its own writes: it keeps the newest `X-Roll-Seq` an answer carried
and sends it back as `X-Roll-Min-Seq`, so a read region never answers older than what this client
wrote or read (docs/secrets/multi-region.md, 4.8).

Tests: `mvn -B -q test` here (CI's `java` job), or without Java installed:
`docker run --rm -v "$PWD":/src -w /src maven:3.9-eclipse-temurin-17 mvn -B -q test`.
