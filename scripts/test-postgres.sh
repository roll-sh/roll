#!/usr/bin/env bash
# Postgres test suite: unit tests, clippy and end-to-end tests against real computes in Docker.
# The end-to-end part also runs roll previews' masking and subset tests on real Postgres
# (rolld's `previews::data` tests marked `needs Docker`).
#
# Only runs when something Postgres-related changed since the last green run (the crates, the
# workspace manifest/lockfile, this script or the CI workflow). `--force` runs regardless;
# `--unit` skips Docker. `--e2e-only` runs just pg-control's Docker tests, even on a
# green checkout. Extra args go to the e2e test binary (e.g. a test name).
set -euo pipefail
cd "$(dirname "$0")/.."

PATHS=(crates/pg-proxy crates/pg-storage crates/pg-remote crates/pg-control crates/rolld crates/roll-cli deploy/postgres
       Cargo.toml Cargo.lock scripts/test-postgres.sh .github/workflows/postgres.yml)
STAMP=target/.test-postgres.hash

force=0 unit_only=0 e2e_only=0 args=()
for a in "$@"; do
  case "$a" in
    --force) force=1 ;;
    --unit) unit_only=1 ;;
    --e2e-only) e2e_only=1 ;;
    *) args+=("$a") ;;
  esac
done

if [[ $e2e_only == 1 && $unit_only == 1 ]]; then
  echo "postgres: choose either --unit or --e2e-only" >&2
  exit 2
fi

if [[ $e2e_only == 0 ]]; then
  hash=$(find "${PATHS[@]}" -type f -not -path '*/target/*' 2>/dev/null | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
  if [[ $force == 0 && ${#args[@]} == 0 && -f $STAMP && "$(cat "$STAMP")" == "$hash" ]]; then
    echo "postgres: no changes since the last green run; skipping (--force to run anyway)"
    exit 0
  fi

  CRATES=(-p pg-proxy -p pg-storage -p pg-remote -p pg-control -p rolld -p roll-cli)
  cargo build "${CRATES[@]}"
  cargo clippy "${CRATES[@]}" --all-targets -- -D warnings
  cargo test "${CRATES[@]}" --lib --bins
  # A made-up engine. A real one, here and in pg-control's e2e and cluster tests: ROLL_ENGINE_BIN.
  cargo test -p pg-remote --test remote --test loads
fi

if [[ $unit_only == 0 ]]; then
  if ! docker info >/dev/null 2>&1; then
    echo "postgres: Docker is not running; start it or pass --unit" >&2
    exit 1
  fi
  # The compute images, pinned in pg-control's config, and the computes' fronts. (The pooled URL's
  # tests build roll's compute image, deploy/postgres, on them.)
  for image in $(grep -o 'postgres:[0-9.]*-alpine@sha256:[0-9a-f]*' crates/pg-control/src/config.rs) \
               $(grep -o 'alpine/socat:[0-9.]*@sha256:[0-9a-f]*' crates/pg-control/src/compute.rs); do
    docker image inspect "$image" >/dev/null 2>&1 || docker pull -q "$image"
  done
  # In deep worktrees target/tmp/<test>/run/wal.sock can exceed SUN_LEN.
  # The harness removes each home itself, except when ROLL_E2E_KEEP is set.
  if [[ -z ${ROLL_E2E_TMP:-} && ${#PWD} -gt 48 ]]; then
    ROLL_E2E_TMP=$(mktemp -d /tmp/roll-pg.XXXXXXXX)
    export ROLL_E2E_TMP
    trap 'rmdir "$ROLL_E2E_TMP" 2>/dev/null || echo "postgres: test homes left in $ROLL_E2E_TMP"' EXIT
  fi
  ROLL_E2E=1 cargo test -p pg-control --test e2e -- --test-threads="${ROLL_E2E_THREADS:-2}" ${args[@]+"${args[@]}"}
  # roll previews' masks and subsets on a real Postgres 18 and through a real pg-control compute
  # (crates/rolld/src/previews/data.rs: every test there marked `needs Docker`, which no other
  # gate runs). Not on `--e2e-only` or with a test's name: those are pg-control's own.
  if [[ $e2e_only == 0 && ${#args[@]} == 0 ]]; then
    cargo test -p rolld --bin rolld -- --ignored previews::data:: --test-threads="${ROLL_E2E_THREADS:-2}"
    # Postgres for a project's members through rolld's real gate (docs/members.md).
    cargo test -p rolld --test auth -- --ignored a_member_reaches_the_projects_postgres
  fi
fi

# Only a full run counts as green.
if [[ $unit_only == 0 && $e2e_only == 0 && ${#args[@]} == 0 ]]; then
  mkdir -p target && echo "$hash" > "$STAMP"
fi
echo "postgres: all green"
