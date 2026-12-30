#!/usr/bin/env bash
# roll secrets' local gate (docs/secrets.md): roll-secrets' tests on SQLite (the store, crypto and
# every route's flows, two nodes on one database), rolld's (the deployment key, roll apps' resolve,
# and the product links: each of rolld's link providers against the real rolld with its products in
# process, crates/rolld/tests/secrets.rs), every route's access class (`rolld --test auth`),
# `roll secrets` and `roll run` (with `--watch`) against roll secrets in process, then typecheck and
# the dashboard's secrets tests. Clippy and the build share the package set (scripts/lib/gate.sh).
#
#   --docker  roll-secrets' flows and nodes again on Postgres 18 (ROLL_CODE_TEST_DATABASE, a
#             container removed afterwards), the product links with Postgres (its computes run
#             in Docker; ROLL_SECRETS_DOCKER=1), and the deployment key on a PKCS#11 token (SoftHSM
#             in a Debian container running roll-secrets-wrap's tests; ROLL_TEST_PKCS11_MODULE), and
#             Vault Transit on a real OpenBao (dev mode; ROLL_TEST_VAULT_ADDR).
#
# Each part runs only when something it covers changed since its last green run; `--force` runs
# them anyway.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib/gate.sh

RUST_PATHS=(crates/roll-secrets crates/roll-secrets-chain crates/roll-secrets-ref crates/roll-secrets-wrap crates/roll-gateway crates/roll-keyshares crates/roll-tls crates/roll-seal crates/roll-crypto crates/roll-dns-update crates/roll-debug-scan crates/*/src/debug-no-credential.txt
            crates/roll-region crates/code-sql crates/rolld/src/region.rs
            crates/roll-oidc crates/roll-workspace crates/rolld/src/secrets.rs crates/rolld/src/secrets crates/rolld/src/sealed.rs
            crates/rolld/tests/secrets.rs crates/rolld/tests/auth.rs crates/roll-access/src/catalog.rs crates/roll-access/src/prefix-reviewed.txt
            crates/roll-cli/src/secrets.rs crates/roll-cli/src/secrets crates/roll-cli/src/mask.rs crates/roll-cli/tests/secrets.rs sdk/testdata/lease-schedule.json sdk/testdata/seal-v2-p256.json
            Cargo.toml Cargo.lock scripts/test-secrets.sh scripts/lib/gate.sh)
WEB_PATHS_SECRETS=(apps/dashboard/src/lib apps/dashboard/src/components/secrets apps/dashboard/src/components/resource apps/dashboard/package.json apps/dashboard/vitest.config.mts
                   pnpm-lock.yaml scripts/test-secrets.sh)
# Pinned by digest (tag@multi-arch index digest), as scripts/test-code.sh's.
POSTGRES_IMAGE=postgres:18-alpine@sha256:123b17998ccaf47e53b502e8c6a1e79afd8f579c6f3eec83c563da026f957395
# Debian 13, as the hosts that run this gate (the test binary runs in it, on its glibc).
SOFTHSM_IMAGE=debian:trixie-slim@sha256:62bd423aeee912639ca8ee681c2b762cb3e25137e0a92b20be455898a9f034ad
# Vault Transit against a real server: OpenBao 2.7.3's dev mode.
OPENBAO_IMAGE=openbao/openbao:2.7.3@sha256:ba4b133eb9586630024e71a617e66f37f29cc3534cdd46a6233e098ceded8dc9

docker=0
for a in "$@"; do
  case "$a" in
    --force) gate_force=1 ;;
    --docker) docker=1 ;;
    *) echo "secrets: unknown argument $a" >&2; exit 2 ;;
  esac
done

TARGETS=(--lib --bin roll --bin rolld --test api --test nodes --test secrets --test auth)
# Which test binaries are secrets' (same-named targets in other packages are skipped).
test_args() {
  case "$1:$2:$3" in
    roll-secrets:* | roll-secrets-chain:* | roll-oidc:* | roll-secrets-ref:* | roll-secrets-wrap:* | roll-gateway:* | roll-keyshares:* | roll-tls:* | roll-seal:* | roll-crypto:* | roll-debug-scan:* | roll-region:*) ;;
    rolld:rolld:bin) ARGS=(secrets sealed region::) ;;
    rolld:secrets:test | rolld:auth:test | roll-cli:secrets:test) ;;
    roll-cli:roll:bin) ARGS=(secrets:: mask::) ;;
    *) return 1 ;;
  esac
}

rust_hash=$(hash_of "${RUST_PATHS[@]}")
if stale "$TARGET/.test-secrets-rust.hash" "$rust_hash"; then
  rust_tests secrets "${TARGETS[@]}"
  echo "$rust_hash" > "$TARGET/.test-secrets-rust.hash"
else
  echo "secrets: Rust unchanged since its last green run; skipping it (--force to run anyway)"
fi

# rolld's own lint, for its secrets code only: gate.sh leaves rolld out of the package set's clippy
# (it would lint every service it links), and CI lints no rolld, so a lint in
# crates/rolld/src/secrets.rs's tests reached main (#1727) and failed every other thread's gate.
# `--no-deps` lints rolld alone.
ROLLD_PATHS=(crates/rolld/src/secrets.rs crates/rolld/src/secrets crates/rolld/src/sealed.rs crates/rolld/src/region.rs crates/rolld/tests/secrets.rs
             Cargo.toml Cargo.lock scripts/test-secrets.sh)
rolld_hash=$(hash_of "${ROLLD_PATHS[@]}")
if [[ ${RUST_CLIPPY:-1} == 1 ]] && stale "$TARGET/.test-secrets-rolld-clippy.hash" "$rolld_hash"; then
  cargo clippy -p rolld --all-targets --no-deps -- -D warnings
  echo "$rolld_hash" > "$TARGET/.test-secrets-rolld-clippy.hash"
fi

web_hash=$(hash_of "${WEB_PATHS_SECRETS[@]}")
if stale "$TARGET/.test-secrets-web.hash" "$web_hash"; then
  pnpm typecheck
  # Every test file whose path names a secret: lib/secret*.test.ts, components/secrets/ and components/resource/secrets/.
  pnpm --filter dashboard exec vitest run secret
  echo "$web_hash" > "$TARGET/.test-secrets-web.hash"
else
  echo "secrets: dashboard unchanged since its last green run; skipping it (--force to run anyway)"
fi

if [[ $docker == 1 ]]; then
  docker_hash=$(hash_of "${RUST_PATHS[@]}" crates/code-sql crates/rolld/src/main.rs)
  if stale "$TARGET/.test-secrets-docker.hash" "$docker_hash"; then
    if ! docker info >/dev/null 2>&1; then
      echo "secrets: --docker needs Docker running" >&2
      exit 1
    fi
    # A fresh database each run: every test makes its own schema, and nothing is left behind.
    pg=roll-secrets-test-pg-$$
    bao=roll-secrets-test-openbao-$$
    trap 'docker rm -fv "$pg" "$bao" >/dev/null 2>&1 || true' EXIT
    docker run -d --rm --name "$pg" --shm-size=1g -p 127.0.0.1::5432 -e POSTGRES_USER=roll -e POSTGRES_PASSWORD=roll -e POSTGRES_DB=roll \
      "$POSTGRES_IMAGE" -c max_connections=3000 -c fsync=off -c synchronous_commit=off -c full_page_writes=off >/dev/null
    port=$(docker port "$pg" 5432/tcp | head -1 | sed 's/.*://')
    for _ in $(seq 60); do docker exec "$pg" pg_isready -U roll -h 127.0.0.1 >/dev/null 2>&1 && break; sleep 1; done
    test_args() { [[ $1:$2 == roll-secrets:api || $1:$2 == roll-secrets:nodes ]]; }
    ROLL_CODE_TEST_DATABASE="postgres://roll:roll@127.0.0.1:$port/roll?sslmode=disable" RUST_CLIPPY=0 rust_tests secrets-pg --test api --test nodes
    # rolld's computes (Postgres 18 by default).
    docker image inspect postgres:18-alpine >/dev/null 2>&1 || docker pull -q postgres:18-alpine
    test_args() { [[ $1:$2 == rolld:secrets ]]; }
    ROLL_SECRETS_DOCKER=1 RUST_CLIPPY=0 rust_tests secrets-docker --test secrets
    # The deployment key on a PKCS#11 token: SoftHSM, a token `roll` with the user PIN 1234.
    wrap_tests=$(cargo test --no-run --message-format=json "${PKGS[@]}" --lib | jq -r 'select(.reason == "compiler-artifact" and .executable != null and .target.name == "roll_secrets_wrap") | .executable')
    out=$(docker run --rm -v "$wrap_tests:/wrap-tests:ro" "$SOFTHSM_IMAGE" sh -c 'apt-get update -qq >/dev/null && apt-get install -y -qq --no-install-recommends softhsm2 >/dev/null 2>&1 &&
      softhsm2-util --init-token --free --label roll --pin 1234 --so-pin 5678 >/dev/null && ROLL_TEST_PKCS11_MODULE=/usr/lib/softhsm/libsofthsm2.so /wrap-tests pkcs11 --nocapture 2>&1') || { echo "$out" >&2; echo "secrets: the PKCS#11 test failed on SoftHSM" >&2; exit 1; }
    if ! grep -q '^test pkcs11::tests::.* ok$' <<< "$out" || grep -q 'skipped: no ROLL_TEST_PKCS11_MODULE' <<< "$out"; then
      echo "$out" >&2; echo "secrets: the PKCS#11 test didn't run on SoftHSM" >&2; exit 1
    fi
    echo "secrets: PKCS#11 on SoftHSM: green"
    # Vault Transit on a real OpenBao (dev mode, its own fake root token): transit on, the key
    # roll-test; `roll secrets key wrap --vault` wraps a fake key, and the wrapper's test wraps,
    # unwraps, rotates and opens the old and the CLI's ciphertexts.
    cargo build "${PKGS[@]}" --bin roll
    docker run -d --rm --name "$bao" --cap-add IPC_LOCK -p 127.0.0.1::8200 "$OPENBAO_IMAGE" \
      server -dev -dev-root-token-id=fake-openbao-dev-root-token -dev-listen-address=0.0.0.0:8200 >/dev/null
    bao_addr="http://127.0.0.1:$(docker port "$bao" 8200/tcp | head -1 | sed 's/.*://')"
    for _ in $(seq 60); do curl -sf "$bao_addr/v1/sys/health" >/dev/null && break; sleep 1; done
    bao_post() { curl -sf -H "x-vault-token: fake-openbao-dev-root-token" -X POST "$@" >/dev/null; }
    bao_post -d '{"type":"transit"}' "$bao_addr/v1/sys/mounts/transit" && bao_post "$bao_addr/v1/transit/keys/roll-test" ||
      { docker logs "$bao" 2>&1 | tail -20 >&2; echo "secrets: OpenBao's transit didn't start" >&2; exit 1; }
    key_file=$(mktemp)
    printf 'fake-deployment-key-0123456789abcdef' > "$key_file"
    cli_setting=$(VAULT_TOKEN=fake-openbao-dev-root-token "$TARGET/debug/roll" secrets key wrap --vault "$bao_addr/v1/transit/keys/roll-test" --file "$key_file") ||
      { rm -f "$key_file"; echo "secrets: roll secrets key wrap --vault failed on OpenBao" >&2; exit 1; }
    rm -f "$key_file"
    out=$(ROLL_TEST_VAULT_ADDR="$bao_addr" ROLL_TEST_VAULT_TOKEN=fake-openbao-dev-root-token ROLL_TEST_VAULT_CLI_SETTING="$cli_setting" "$wrap_tests" vault::tests::a_real_openbao --nocapture 2>&1) ||
      { echo "$out" >&2; echo "secrets: the Vault Transit test failed on OpenBao" >&2; exit 1; }
    if ! grep -q '^test vault::tests::a_real_openbao.* ok$' <<< "$out" || grep -q 'skipped: no ROLL_TEST_VAULT_ADDR' <<< "$out"; then
      echo "$out" >&2; echo "secrets: the Vault Transit test didn't run on OpenBao" >&2; exit 1
    fi
    docker rm -fv "$bao" >/dev/null
    echo "secrets: Vault Transit on OpenBao: green"
    echo "$docker_hash" > "$TARGET/.test-secrets-docker.hash"
  else
    echo "secrets: --docker: nothing it covers changed since its last green run; skipping it (--force to run anyway)"
  fi
fi
echo "secrets: green"
