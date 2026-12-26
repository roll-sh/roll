# roll secrets for Ruby

A client for roll secrets (docs/secrets.md, "Consumption") with the same surface as
`@roll/secrets`, `sdk/go/secrets` and `sdk/python/roll_secrets`: an environment's values (or their
export as text), the runtime resolve (sealed to a key only this process holds, if asked), the digest
that moves when the values would, a watch that long-polls it and renews dynamic leases, one key's
record, stored value, writes and TOTP code, and transit encryption keys. Ruby's standard library
only (`net/http`, `json`, `openssl`), sealed resolves included.

## Install

The package isn't published yet. Install it from this repository:

```sh
git clone --depth 1 https://github.com/roll-sh/roll
(cd roll/sdk/ruby/roll_secrets && gem build roll_secrets.gemspec && gem install --local roll_secrets-0.1.0.gem)
```

Or in a Gemfile:

```ruby
gem "roll_secrets", path: "../roll/sdk/ruby/roll_secrets"
```

## Use

```ruby
require "roll_secrets"

# ROLL_API_URL and ROLL_TOKEN (a roll token with a rule on the project), or ROLL_IDENTITY for a
# workload identity's login with the workload's own OIDC token: no long-lived token in CI.
c = RollSecrets.from_env
v = c.values("production")                        # v.values["DATABASE_URL"]
v = c.values("production", dynamic: false)        # no dynamic credential issued: named in v.dynamic
v = c.values("production", resolve: false)        # references as written
text = c.export("production", "dotenv")           # also shell, json, yaml, docker, kubernetes

key = RollSecrets.generate_key                     # sealed to a key only this process holds (p256: true for a FIPS build of rolld)
v = c.resolve_sealed("production", "app:web", key)

stop = RollSecrets::Stop.new                       # stop.set ends the watch
Thread.new { c.watch("production", stop: stop) { |v| reload(v.values) } }
# Each dynamic credential's lease is renewed at two thirds of the life it has left (a failed renewal
# tried again well before it ends); revoke_on_stop: true revokes the leases a change replaced, then
# the last ones when stop is set (docs/secrets.md, "Renewing leases").
# A change that doesn't resolve (a link down for a moment) keeps the running values and is read
# again after a backoff until it resolves.

c.secret("production", "STRIPE_KEY")               # its record, never its value (nil: no such key)
c.stored_value("production", "DATABASE_URL")       # as stored: a reference as written (audited)
c.set("production", "FEATURE_FLAG", "on", comment: "rollout")
c.delete("production", "FEATURE_FLAG")             # .deleted is false when it wasn't there
c.totp("production", "REGISTRY_TOTP").code         # roll's code; RollSecrets.totp_at(seed) computes one here

cards = c.transit("cards")                         # an encryption key that stays in roll
ct = cards.encrypt(card_number, "order:42")
# Read per request? Keep answers 30 s, then ask for what changed since (`…/values/delta`:
# nothing while unchanged, only the changed keys after a change). A watch reads changes the same way.
c = RollSecrets::Client.new(api, token, cache_ttl: 30, cache_size: 100)
```

Which token the client holds decides what it reads: a roll token (`rlt_…`) with a rule on the
project, a workload identity's login, the operator token, or a person's own sign-in (a connection
they signed in themselves, `roll login`'s `rlo_…`). Only that last one reads the person's personal
overrides in `values`; `set` and `delete` act on the shared value.

Logins: `RollSecrets.from_env` reads `ROLL_API_URL`, `ROLL_TOKEN` or `ROLL_IDENTITY`, and
`ROLL_PROJECT`. `RollSecrets.login_with_identity(api, identity, token_source)` logs in as a workload
identity, calling `token_source` for a fresh OIDC token at each login;
`RollSecrets.oidc_token_from_env(api)` is the source `from_env` uses (`ROLL_OIDC_TOKEN`, the file
`ROLL_OIDC_TOKEN_FILE` names, or GitHub Actions' token for `ROLL_OIDC_AUDIENCE`, by default the API's
URL).

`Values` lists, beside `values`: `problems`, `leases`, `dynamic`, `linked`, `links` (each linked
key's resource kind and resource), `plain` (linked keys that aren't credentials, such as a host:
logs may show them), `withheld` (sensitive keys left out), `sensitive` (sensitive keys included: a
runtime's read, never to be shown), `followed` and `digest`.

Failures raise `RollSecrets::SecretsError` (`status`, `code` and roll's message, never a value):
`approval_required` for a protected environment's write, `unresolved` for a key that doesn't read,
`maker_unreachable` (403) when whoever chose a reference can no longer reveal there, `gone` (410).
`inspect` on `Values`, `Totp`, `Client` and `Transit` names keys and ids, never a value, code or
token. No request follows a redirect (Net::HTTP follows none): a 3xx is a `SecretsError` with the
code `redirect`, naming the status and nothing of the body (set the API's URL to where it points).
A client keeps one connection to roll per thread (Net::HTTP), reopened after an error or once the
server closed it, through the proxy the environment names: a watch's long polls and repeated reads
pay one TLS handshake, not one each.

## Rails

Load an environment's values into `ENV` at boot, before anything reads them, in
`config/application.rb` after `Bundler.require`:

```ruby
# config/application.rb
require "roll_secrets"

# What's already set wins, so a developer's own .env or shell still overrides roll.
RollSecrets.from_env.resolve(ENV.fetch("ROLL_ENVIRONMENT", Rails.env), "app:web").values.each do |k, v|
  ENV[k] ||= v
end
```

`database.yml`, `cable.yml` and initializers then read `ENV["DATABASE_URL"]` as usual. To keep
values out of `ENV` (child processes inherit it), hold them in the configuration instead, the way
`Rails.application.credentials` is read:

```ruby
# config/initializers/roll_secrets.rb
Rails.application.config.x.secrets =
  RollSecrets.from_env.resolve(ENV.fetch("ROLL_ENVIRONMENT", Rails.env), "app:web").values.freeze

# anywhere
Stripe.api_key = Rails.configuration.x.secrets.fetch("STRIPE_SECRET_KEY")
```

`resolve` with a consumer (`app:web`) is what a running service gets: dynamic credentials' leases
are the consumer's, and the read is the consumer's in the audit log. Use `values` for a one-off
read. A server with several processes (Puma's workers) reads once at boot, before forking.

A sealed resolve's key is X25519 (`roll-seal-v1`) unless `generate_key(p256: true)` makes a P-256
one (`roll-seal-v2-p256`), which a FIPS build of rolld needs (it refuses X25519); `open_sealed`
opens either box, each only with a key of its curve (docs/secrets.md, "Sealed boxes"). A saved
P-256 key comes back with `RollSecrets::Seal.private_key(scalar, p256: true)`.

Across regions, a client reads its own writes: it keeps the newest `X-Roll-Seq` an answer carried
and sends it back as `X-Roll-Min-Seq`, so a read region never answers older than what this client
wrote or read (docs/secrets/multi-region.md, 4.8).

Tests: `rake` here (or `ruby -Ilib -Itest -e 'Dir["test/*_test.rb"].each { |f| require_relative f }'`;
CI's `sdk` job), or without Ruby installed:
`docker run --rm -v "$PWD":/src -w /src ruby:3.3-slim rake`.
