#!/usr/bin/env bash
# What the agent sandbox image (deploy/agent/Dockerfile) is built from at the commit checked out,
# as one hash: the `roll` binary's crates and everything they depend on (the workspace's own and
# vendored crates by their trees in git, the rest by name, version and source), the workspace's
# manifest and cargo config, and deploy/agent/ (the Dockerfile pins the proxy release and the
# provider CLIs). The same hash is the same image: .github/workflows/agent-image.yml reuses the
# image it tagged inputs-<hash> instead of building it again. Reads HEAD, not the working tree.
#
# roll's CI machines' images (.github/workflows/ci-image.yml) ask with their own directory and
# workflow, after `--`, in place of the agent image's.
#
#   deploy/agent/inputs.sh          the hash
#   deploy/agent/inputs.sh --list   what goes into it, one line each
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

# roll-cli's closure over normal and build dependencies (dev dependencies don't reach the binary),
# for the sandboxes' platform. Path crates as their directory, the others as their package id.
deps=$(cargo metadata --locked --format-version 1 --filter-platform x86_64-unknown-linux-gnu |
  jq -r --arg root "$root/" '
    (.resolve.nodes | INDEX(.id)) as $nodes
    | (.packages | INDEX(.id)) as $pkgs
    | def next: [.[] | $nodes[.].deps[] | select(any(.dep_kinds[]; .kind != "dev")) | .pkg] + . | unique;
      [.packages[] | select(.name == "roll-cli" and .source == null) | .id]
    | if length != 1 then error("no roll-cli in the workspace") else . end
    | until(next == .; next)
    | .[] | $pkgs[.]
    | if .source == null then "path \(.manifest_path | ltrimstr($root) | rtrimstr("/Cargo.toml"))" else "dep \(.id)" end' |
  LC_ALL=C sort)

list=
[ "${1:-}" != --list ] || { list=1; shift; }
[ "${1:-}" != -- ] || shift
paths=(Cargo.toml .cargo)
if [ $# -gt 0 ]; then paths+=("$@"); else paths+=(deploy/agent .github/workflows/agent-image.yml); fi
while read -r kind what; do
  [ "$kind" = path ] && paths+=("$what")
done <<<"$deps"

inputs() {
  grep '^dep ' <<<"$deps"
  git ls-tree HEAD -- "${paths[@]}"
}

if [ -n "$list" ]; then
  inputs
else
  inputs | sha256sum | cut -c1-40
fi
