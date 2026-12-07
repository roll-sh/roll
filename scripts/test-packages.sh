#!/usr/bin/env bash
# roll packages' local gate (docs/packages/README.md): oci-proto's and packages-control's tests on
# SQLite (the registry, the control API, auth, garbage collection, retention and metering), rolld's
# (the registry behind its gate, every route's access class: `rolld --test auth`), `roll packages`
# against the registry in process, then typecheck and the dashboard's packages and reserved-names
# tests. Clippy and the build share the package set (scripts/lib/gate.sh).
#
#   --docker  packages-control's tests again on Postgres 18 (ROLL_CODE_TEST_DATABASE, a container
#             removed afterwards), and real clients against rolld: oras pushes, pulls, attaches
#             and discovers an artifact, helm pushes and pulls a chart (ROLL_PACKAGES_DOCKER=1).
#
# Each part runs only when something it covers changed since its last green run; `--force` runs
# them anyway. The conformance suite is `pnpm test:oci-conformance`.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib/gate.sh

RUST_PATHS=(crates/oci-proto crates/packages-control crates/rolld/src/packages.rs crates/rolld/src/access.rs crates/rolld/src/auth.rs
            crates/rolld/tests/packages.rs crates/rolld/tests/auth.rs crates/roll-access/src/catalog.rs crates/roll-access/src/prefix-reviewed.txt
            crates/roll-edge/src/hosts.rs crates/roll-cli/src/packages.rs crates/roll-cli/tests/packages.rs
            Cargo.toml Cargo.lock scripts/test-packages.sh scripts/lib/gate.sh)
WEB_PATHS_PACKAGES=(apps/dashboard/src/lib apps/dashboard/src/components apps/dashboard/src/routes apps/dashboard/package.json apps/dashboard/vitest.config.mts
                    pnpm-lock.yaml scripts/test-packages.sh)
# Pinned by digest (tag@multi-arch index digest), as scripts/test-code.sh's.
POSTGRES_IMAGE=postgres:18-alpine@sha256:123b17998ccaf47e53b502e8c6a1e79afd8f579c6f3eec83c563da026f957395
# The clients crates/rolld/tests/packages.rs runs (pinned there too; pulled here first so a slow
# pull isn't the test's).
ORAS_IMAGE=ghcr.io/oras-project/oras:v1.2.3@sha256:63266a046d1cf5ebebb1461733ed7548148f122e0d422096e177cfa70b521cb1
HELM_IMAGE=alpine/helm:3.19.0@sha256:aef9b56f64e866207d9591d0abd8f6d767b36aadd12edf68f8a719716d9d29c9

docker=0
for a in "$@"; do
  case "$a" in
    --force) gate_force=1 ;;
    --docker) docker=1 ;;
    *) echo "packages: unknown argument $a" >&2; exit 2 ;;
  esac
done

TARGETS=(--lib --bin roll --bin rolld --test api --test auth --test gc --test metering --test registry --test packages)
# Which test binaries are packages' (same-named targets in other packages are skipped).
test_args() {
  case "$1:$2:$3" in
    oci-proto:* | packages-control:*) ;;
    rolld:rolld:bin) ARGS=(packages) ;;
    rolld:packages:test | rolld:auth:test | roll-cli:packages:test) ;;
    roll-cli:roll:bin) ARGS=(packages::) ;;
    *) return 1 ;;
  esac
}

rust_hash=$(hash_of "${RUST_PATHS[@]}")
if stale "$TARGET/.test-packages-rust.hash" "$rust_hash"; then
  rust_tests packages "${TARGETS[@]}"
  echo "$rust_hash" > "$TARGET/.test-packages-rust.hash"
else
  echo "packages: Rust unchanged since its last green run; skipping it (--force to run anyway)"
fi

# rolld's own lint, for its packages code only: gate.sh leaves rolld out of the package set's
# clippy (it would lint every service it links). `--no-deps` lints rolld alone.
ROLLD_PATHS=(crates/rolld/src/packages.rs crates/rolld/tests/packages.rs Cargo.toml Cargo.lock scripts/test-packages.sh)
rolld_hash=$(hash_of "${ROLLD_PATHS[@]}")
if [[ ${RUST_CLIPPY:-1} == 1 ]] && stale "$TARGET/.test-packages-rolld-clippy.hash" "$rolld_hash"; then
  cargo clippy -p rolld --all-targets --no-deps -- -D warnings
  echo "$rolld_hash" > "$TARGET/.test-packages-rolld-clippy.hash"
fi

web_hash=$(hash_of "${WEB_PATHS_PACKAGES[@]}")
if stale "$TARGET/.test-packages-web.hash" "$web_hash"; then
  pnpm typecheck
  # Every test file whose path names packages, and the reserved names (`packages`, `v2`).
  pnpm --filter dashboard exec vitest run packages reserved-names
  echo "$web_hash" > "$TARGET/.test-packages-web.hash"
else
  echo "packages: dashboard unchanged since its last green run; skipping it (--force to run anyway)"
fi

if [[ $docker == 1 ]]; then
  docker_hash=$(hash_of "${RUST_PATHS[@]}" crates/code-sql crates/rolld/src/main.rs)
  if stale "$TARGET/.test-packages-docker.hash" "$docker_hash"; then
    if ! docker info >/dev/null 2>&1; then
      echo "packages: --docker needs Docker running" >&2
      exit 1
    fi
    # A fresh database each run: every test makes its own schema, and nothing is left behind.
    pg=roll-packages-test-pg-$$
    trap 'docker rm -fv "$pg" >/dev/null 2>&1 || true' EXIT
    docker run -d --rm --name "$pg" --shm-size=1g -p 127.0.0.1::5432 -e POSTGRES_USER=roll -e POSTGRES_PASSWORD=roll -e POSTGRES_DB=roll \
      "$POSTGRES_IMAGE" -c max_connections=1000 -c fsync=off -c synchronous_commit=off -c full_page_writes=off >/dev/null
    port=$(docker port "$pg" 5432/tcp | head -1 | sed 's/.*://')
    for _ in $(seq 60); do docker exec "$pg" pg_isready -U roll -h 127.0.0.1 >/dev/null 2>&1 && break; sleep 1; done
    test_args() { [[ $1 == packages-control ]]; }
    ROLL_CODE_TEST_DATABASE="postgres://roll:roll@127.0.0.1:$port/roll?sslmode=disable" RUST_CLIPPY=0 rust_tests packages-pg --test api --test auth --test gc --test metering --test registry
    for image in "$ORAS_IMAGE" "$HELM_IMAGE"; do
      docker image inspect "$image" >/dev/null 2>&1 || docker pull -q "$image" >/dev/null
    done
    test_args() { [[ $1:$2 == rolld:packages ]]; }
    ROLL_PACKAGES_DOCKER=1 RUST_CLIPPY=0 rust_tests packages-docker --test packages
    echo "$docker_hash" > "$TARGET/.test-packages-docker.hash"
  else
    echo "packages: --docker unchanged since its last green run; skipping it (--force to run anyway)"
  fi
fi
