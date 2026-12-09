#!/usr/bin/env bash
# The OCI distribution-spec conformance suite against roll packages: a fresh rolld (roll code and
# roll packages, every listener on port 0), an org and its owner token, and the suite's image in
# Docker with pull, push, content discovery and content management on. Every test's outcome is
# compared with tests/oci-conformance/expected.txt (the tests known not to pass, and why): a
# regression fails, and so does an unexpected pass (take its line out). The test is
# crates/rolld/tests/packages.rs, `oci_conformance`.
#
# The suite's image: ghcr.io/opencontainers/distribution-spec/conformance (linux/amd64 only;
# Rosetta or QEMU elsewhere), pinned by digest in the test, configured by its own variables
# (OCI_ROOT_URL, OCI_NAMESPACE, OCI_CROSSMOUNT_NAMESPACE, OCI_USERNAME, OCI_PASSWORD,
# OCI_TEST_PULL, OCI_TEST_PUSH, OCI_TEST_CONTENT_DISCOVERY, OCI_TEST_CONTENT_MANAGEMENT,
# OCI_REPORT_DIR). `OCI_DEBUG=1` prints every request and answer.
#
# It runs only when something it covers changed since its last green run; `--force` runs it anyway.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib/gate.sh

IMAGE=ghcr.io/opencontainers/distribution-spec/conformance:v1.1.1@sha256:609201aab0905b1e90ded490e5f0dbaadc9a4bef98aca4cd38ff308f588ed27a
PATHS=(crates/oci-proto crates/packages-control crates/rolld/src/packages.rs crates/rolld/src/auth.rs crates/rolld/src/main.rs crates/rolld/tests/packages.rs
       tests/oci-conformance Cargo.toml Cargo.lock scripts/test-oci-conformance.sh)

for a in "$@"; do
  case "$a" in
    --force) gate_force=1 ;;
    *) echo "oci-conformance: unknown argument $a" >&2; exit 2 ;;
  esac
done

h=$(hash_of "${PATHS[@]}")
if ! stale "$TARGET/.test-oci-conformance.hash" "$h"; then
  echo "oci-conformance: unchanged since its last green run; skipping it (--force to run anyway)"
  exit 0
fi
if ! docker info >/dev/null 2>&1; then
  echo "oci-conformance: needs Docker running" >&2
  exit 1
fi
docker image inspect "$IMAGE" >/dev/null 2>&1 || docker pull -q --platform linux/amd64 "$IMAGE" >/dev/null
ROLL_OCI_CONFORMANCE=1 cargo test -p rolld --test packages oci_conformance -- --nocapture
echo "$h" > "$TARGET/.test-oci-conformance.hash"
