#!/usr/bin/env bash
# roll code agents' local gate (docs/code/agents.md; docs/code/test-coverage.md maps features to
# tests): clippy and the tests of agent-proto, agent-host (orchestrator, providers against recorded
# transcripts, worktrees, terminals, the MCP server, the relay link), the relay's tests in
# code-control (agents, code access, the auth matrix, MCP agent tools, the coverage map), roll's
# model gateway (model-gateway, the relay's gateway routes, `roll gateway`), `roll agent` against a
# live relay, then typecheck and the dashboard's and desktop app's tests (scripts/lib/gate.sh);
# then the install script against a local release and an end to end run of the real binaries
# (scripts/agents-e2e.mjs): rolld --code-only, `roll agent login` approved through the API,
# `ROLL_AGENT_FAKE=1 roll agent up`, a streamed run with an approval, its checkpoint and diff, a
# share read anonymously, orchestration, and `roll agent logout`; when the dashboard changed, also
# the dashboard in a production build serving the canvas and the share page.
#
# Each part runs only when something it covers changed since its last green run: the Rust tests,
# the web tests, the binaries' end to end run, and its dashboard half. `--force` runs everything;
# `--unit` skips the install check and the end to end run.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib/gate.sh

RUST_PATHS=(crates/agent-proto crates/roll-secrets-ref crates/roll-seal crates/agent-host crates/model-gateway crates/code-control/src/agents
            crates/code-control/tests/{agents,agents_code,agents_gateway,automations,linear,mcp,routes,coverage_map}.rs crates/code-control/tests/common
            crates/roll-cli/src/agent.rs crates/roll-cli/tests/agent.rs crates/roll-cli/src/gateway.rs crates/roll-cli/tests/gateway.rs crates/roll-cli/Cargo.toml
            docs/code/test-coverage.md Cargo.toml Cargo.lock scripts/test-agents.sh scripts/lib/gate.sh)
E2E_PATHS=("${RUST_PATHS[@]}" crates/code-control/src crates/rolld/src apps/dashboard/public/install.sh scripts/agents-e2e.mjs)
DASH_PATHS=(apps/dashboard/src apps/dashboard/public apps/dashboard/package.json apps/dashboard/vite.config.ts apps/dashboard/chunks.ts apps/dashboard/card-code.ts apps/dashboard/server.mjs apps/dashboard/tsconfig.json
            packages/brand/src pnpm-lock.yaml scripts/agents-e2e.mjs)

unit_only=0
for a in "$@"; do
  case "$a" in
    --force) gate_force=1 ;;
    --unit) unit_only=1 ;;
    *) echo "agents: unknown argument $a" >&2; exit 2 ;;
  esac
done
need_git agents

# Which test binaries are the agents' (the build has every lib in the package set; code-control's
# and roll-cli's are filtered to their agents parts; same-named targets elsewhere are skipped).
test_args() {
  case "$1:$2:$3" in
    agent-proto:* | agent-host:* | model-gateway:*) ;;
    code-control:code_control:lib) ARGS=(agents cluster::) ;;
    code-control:routes:test) ARGS=(agents) ;;
    code-control:mcp:test) ARGS=(agent) ;;
    code-control:agents:test | code-control:agents_code:test | code-control:agents_gateway:test | code-control:automations:test | code-control:linear:test | code-control:coverage_map:test) ;;
    roll-cli:roll:bin) ARGS=(coverage) ;;
    roll-cli:agent:test | roll-cli:gateway:test) ;;
    *) return 1 ;;
  esac
}

rust_hash=$(hash_of "${RUST_PATHS[@]}")
if stale "$TARGET/.test-agents-rust.hash" "$rust_hash"; then
  targets=(--lib --bin roll)
  for f in crates/{agent-proto,agent-host,model-gateway}/tests/*.rs; do targets+=(--test "$(basename "$f" .rs)"); done
  targets+=(--test agents --test agents_code --test agents_gateway --test automations --test linear --test coverage_map --test routes --test mcp --test agent --test gateway)
  rust_tests agents "${targets[@]}"
  # Two users (agent-host/tests/users.rs) switches users, so it skips itself unless it's root: the
  # same binary again, as root, in a container with only the capabilities it needs. Off Linux it's
  # built in a container first (its target is the volume roll-users-test, kept between runs).
  if docker info >/dev/null 2>&1; then
    if [[ $(uname -s) == Linux ]]; then
      users=$(cargo test --no-run --message-format=json "${PKGS[@]}" --test users 2>/dev/null |
        jq -r 'select(.reason == "compiler-artifact" and .executable != null and .target.name == "users") | .executable' | tail -1)
    else
      users="$TARGET/users-linux"
      docker run --rm -v "$PWD:/src:ro" -v roll-users-test:/target -w /src -e CARGO_TARGET_DIR=/target -e CARGO_HOME=/target/cargo \
        -e CARGO_PROFILE_DEV_DEBUG=0 rust:1-trixie sh -ec '
          bin=$(cargo test --locked --no-run -p agent-host --test users 2>&1 | tee /dev/stderr | grep -o "/target/debug/[^)]*/users-[0-9a-f]*")
          cat "$bin"' > "$users"
      chmod +x "$users"
    fi
    docker run --rm --init --security-opt no-new-privileges --cap-drop ALL -e ROLL_USERS_TEST_CONTAINER=1 \
      --cap-add SETUID --cap-add SETGID --cap-add KILL --cap-add CHOWN --cap-add DAC_OVERRIDE --cap-add FOWNER --cap-add SETPCAP \
      -v "$(realpath "$users"):/users:ro" buildpack-deps:trixie-scm /users
  else
    echo "agents: no Docker; agent-host's two-users test ran only as this user (it skips itself)"
  fi
  echo "$rust_hash" > "$TARGET/.test-agents-rust.hash"
else
  echo "agents: Rust unchanged since its last green run; skipping it (--force to run anyway)"
fi

web_tests agents

[[ $unit_only == 1 ]] && { echo "agents: unit tests green"; exit 0; }

e2e_hash=$(hash_of "${E2E_PATHS[@]}")
dash_hash=$(hash_of "${DASH_PATHS[@]}")
e2e=0 dash=0
stale "$TARGET/.test-agents.hash" "$e2e_hash" && e2e=1
stale "$TARGET/.test-agents-dashboard.hash" "$dash_hash" && dash=1
if [[ $e2e == 0 && $dash == 0 ]]; then
  echo "agents: no changes since the last green end to end run; skipping it (--force to run anyway)"
  exit 0
fi
# roll and rolld as the integration tests build them (target/debug), so they share the package
# set's artifacts instead of a `cargo build` with its own features.
cargo test --no-run "${PKGS[@]}" --test agent --test code_cluster_e2e >/dev/null

if [[ $e2e == 1 ]]; then
  # The install script, against a release served from a local directory: the right asset for this
  # machine, a checksum that matches, and one that doesn't.
  work=$(mktemp -d "${TMPDIR:-/tmp}/roll-agents-install.XXXXXX")
  trap 'rm -rf "$work"' EXIT
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    Linux-aarch64) target=aarch64-unknown-linux-gnu ;;
    Darwin-x86_64) target=x86_64-apple-darwin ;;
    Darwin-arm64) target=aarch64-apple-darwin ;;
    *) target="" ;;
  esac
  if [[ -n $target ]]; then
    mkdir -p "$work/rel/download/cli-v9.9.9" "$work/pkg"
    # Stripped: gzipping the 450 MB debug binary took most of this check's 19 s.
    strip -o "$work/pkg/roll" "$TARGET/debug/roll" 2>/dev/null || cp "$TARGET/debug/roll" "$work/pkg/roll"
    tar -C "$work/pkg" -czf "$work/rel/download/cli-v9.9.9/roll-$target.tar.gz" roll
    (cd "$work/rel/download/cli-v9.9.9" && shasum -a 256 "roll-$target.tar.gz" > SHA256SUMS)
    # With no ROLL_VERSION it takes the newest release that isn't a draft or a prerelease (only
    # cli-v9.9.9 has downloads), and a named prerelease says what it is.
    release() { printf '{ "tag_name": "%s", "author": { "login": "a" }, "draft": %s, "prerelease": %s, "assets": [] }' "$@"; }
    echo "[$(release cli-v9.9.11 true false), $(release cli-v9.9.10 false true), $(release cli-v9.9.9 false false), $(release cli-v9.9.8 false false)]" > "$work/releases.json"
    echo "[$(release cli-v9.9.9 false true)]" > "$work/prereleases.json"
    ROLL_RELEASES="file://$work/rel" ROLL_RELEASES_API="file://$work/releases.json" ROLL_INSTALL_DIR="$work/bin" sh apps/dashboard/public/install.sh
    "$work/bin/roll" agent --help >/dev/null
    [[ ! -e $work/bin/rolld ]]
    # Again, with the agent in the background: it says that agent keeps the old roll, and how to
    # restart it.
    mkdir -p "$work/home/Library/LaunchAgents" "$work/home/.config/systemd/user"
    touch "$work/home/Library/LaunchAgents/sh.roll.agent.plist" "$work/home/.config/systemd/user/roll-agent.service"
    HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config" ROLL_RELEASES="file://$work/rel" ROLL_RELEASES_API="file://$work/releases.json" \
      ROLL_INSTALL_DIR="$work/bin" sh apps/dashboard/public/install.sh 2>"$work/err"
    grep -q "the version that was here already" "$work/err"
    grep -q "restart it: roll agent service install" "$work/err"
    # A release whose rolld isn't there yet: --with-rolld installs nothing and names the newest one
    # that has it (this older one lists it in SHA256SUMS, as cli-v0.0.1 does).
    mkdir -p "$work/rel/download/cli-v9.9.8"
    echo "0000000000000000000000000000000000000000000000000000000000000000  rolld-$target.tar.gz" > "$work/rel/download/cli-v9.9.8/SHA256SUMS"
    if ROLL_RELEASES="file://$work/rel" ROLL_RELEASES_API="file://$work/releases.json" ROLL_INSTALL_DIR="$work/none" \
      sh apps/dashboard/public/install.sh --with-rolld 2>"$work/err"; then
      echo "agents: install.sh --with-rolld said nothing about a release that has no rolld yet" >&2
      exit 1
    fi
    grep -q "cli-v9.9.9's rolld is still being built.*ROLL_VERSION=cli-v9.9.8" "$work/err"
    [[ ! -e $work/none ]]
    # --with-rolld adds rolld, checked the same way; a rolld that doesn't match installs neither.
    mkdir -p "$work/pkgd" && printf '#!/bin/sh\necho rolld 9.9.9\n' > "$work/pkgd/rolld"
    tar -C "$work/pkgd" -czf "$work/rel/download/cli-v9.9.9/rolld-$target.tar.gz" rolld
    (cd "$work/rel/download/cli-v9.9.9" && shasum -a 256 "rolld-$target.tar.gz" > SHA256SUMS.rolld)
    ROLL_RELEASES="file://$work/rel" ROLL_RELEASES_API="file://$work/prereleases.json" ROLL_VERSION=9.9.9 ROLL_INSTALL_DIR="$work/bin" \
      sh apps/dashboard/public/install.sh --with-rolld 2>"$work/err"
    grep -q "cli-v9.9.9 is a prerelease" "$work/err"
    [[ $("$work/bin/rolld") == "rolld 9.9.9" ]]
    rm "$work/bin/roll" "$work/bin/rolld"
    echo "0000000000000000000000000000000000000000000000000000000000000000  rolld-$target.tar.gz" > "$work/rel/download/cli-v9.9.9/SHA256SUMS.rolld"
    if ROLL_RELEASES="file://$work/rel" ROLL_VERSION=9.9.9 ROLL_INSTALL_ROLLD=1 ROLL_INSTALL_DIR="$work/bin" sh apps/dashboard/public/install.sh 2>"$work/err"; then
      echo "agents: install.sh --with-rolld installed a rolld that doesn't match its checksum" >&2
      exit 1
    fi
    grep -q "rolld-$target.tar.gz doesn't match its checksum" "$work/err"
    [[ ! -e $work/bin/roll && ! -e $work/bin/rolld ]]
    echo "0000000000000000000000000000000000000000000000000000000000000000  roll-$target.tar.gz" > "$work/rel/download/cli-v9.9.9/SHA256SUMS"
    if ROLL_RELEASES="file://$work/rel" ROLL_VERSION=cli-v9.9.9 ROLL_INSTALL_DIR="$work/bin" sh apps/dashboard/public/install.sh 2>"$work/err"; then
      echo "agents: install.sh installed a download that doesn't match its checksum" >&2
      exit 1
    fi
    grep -q "doesn't match its checksum" "$work/err"
    [[ ! -e $work/bin/roll ]]
    # A download roll's release workflow didn't attest is refused when provenance is required.
    (cd "$work/rel/download/cli-v9.9.9" && shasum -a 256 "roll-$target.tar.gz" > SHA256SUMS)
    if ROLL_VERIFY=attestation ROLL_RELEASES="file://$work/rel" ROLL_VERSION=9.9.9 ROLL_INSTALL_DIR="$work/bin" sh apps/dashboard/public/install.sh 2>"$work/err"; then
      echo "agents: install.sh installed a download with no build provenance under ROLL_VERIFY=attestation" >&2
      exit 1
    fi
    grep -q "provenance" "$work/err"
    [[ ! -e $work/bin/roll ]]
    # With an install code it connects this computer once roll is installed (`roll agent login`
    # with the code in its environment): a code roll doesn't take (nothing answers here) stops it
    # with what to do, roll installed; an option it doesn't know installs nothing.
    if ROLL_RELEASES="file://$work/rel" ROLL_VERSION=9.9.9 ROLL_INSTALL_DIR="$work/bin" ROLL_AGENT_CONFIG="$work/agent.json" \
      sh apps/dashboard/public/install.sh rli_0000 --api http://127.0.0.1:9 2>"$work/err"; then
      echo "agents: install.sh connected with a code nothing accepted" >&2
      exit 1
    fi
    grep -q "copy a fresh command" "$work/err"
    [[ -x $work/bin/roll && ! -e $work/agent.json ]]
    if sh apps/dashboard/public/install.sh --frobnicate 2>"$work/err"; then exit 1; fi
    grep -q "unknown option --frobnicate" "$work/err"
    echo "agents: install.sh checks out"
  fi
fi

s=$(date +%s)
if [[ $dash == 1 ]]; then
  node scripts/agents-e2e.mjs "$TARGET/debug"
else
  echo "agents: the dashboard is unchanged since its last green end to end run; leaving out its build (--force to include it)"
  node scripts/agents-e2e.mjs "$TARGET/debug" --no-dashboard
fi
echo "agents: end to end run took $(( $(date +%s) - s ))s"

echo "$e2e_hash" > "$TARGET/.test-agents.hash"
[[ $dash == 1 ]] && echo "$dash_hash" > "$TARGET/.test-agents-dashboard.hash"
echo "agents: all green"
