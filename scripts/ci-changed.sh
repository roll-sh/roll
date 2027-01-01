#!/usr/bin/env bash
# What the merge gate (.github/workflows/ci.yml) has to run for a change: reads the changed paths, one
# a line, and prints a line for GITHUB_OUTPUT for each group of jobs. `all` as the argument: everything
# (the timed run on main, a run by hand, a change of the gate itself, or changed paths nobody could tell).
#
#   git diff --name-only HEAD^1 HEAD | scripts/ci-changed.sh pull_request
#
# A path with `routes:` before it: lines of that file changed that say which routes there are, or what stands in front of them.
#
# A job that reads files of another part of the repository is named with them below: when a test
# starts to read one more, add it here.
set -euo pipefail
event=${1:-all}
paths=$(cat)
[ -n "$paths" ] || event=all
if grep -qxE '\.github/workflows/ci\.yml|\.github/actions/.*|scripts/ci-.*' <<<"$paths"; then everything=1; else everything=; fi
[ "$event" = all ] && everything=1

# touched <pattern> [<pattern of paths that don't count>]
touched() {
  [ -n "$everything" ] && return 0
  # Not -q: it ends at its first line, the grep before it then fails on a long list, and with pipefail
  # a change of many files would count as one of none.
  grep -E "^($1)" <<<"$paths" | grep -vE "^(${2:-$^})" > /dev/null
}
yes() { if touched "$@"; then echo true; else echo false; fi; }

# roll's server and the crates around it. pg-engine isn't part of it: its suites run on its own branch.
engine='crates/(pg-engine|pg-icu|pg-snowball)/|vendor/crossbeam-skiplist/'
crates='crates/|vendor/|Cargo\.|\.cargo/|rust-toolchain|docs/|deploy/|tests/|sdk/testdata/|sdk/terraform-provider-roll/internal/provider/access_policy\.go'
crates+='|apps/dashboard/src/(assets/|lib/[a-z-]*catalog(ue)?\.)|apps/dashboard/public/icon\.svg'
rust=$(yes "$crates" "$engine")
echo "rust=$rust"

# The dashboard, the desktop app, the packages, the VS Code extension.
web='apps/|packages/|[^/]*\.(json|yaml|mjs|ts)$|\.npmrc|patches/|scripts/typecheck\.mjs|sdk/testdata/'
web+='|crates/apps-control/src/|crates/agent-proto/src/automation\.rs|crates/code-control/src/agents/automations/|crates/roll-secrets/src/dotenv-cases\.json|docs/apps/openapi\.json|crates/roll-billing/src/(plans|machines|ci)\.rs'
echo "web=$(yes "$web")"

echo "go=$(yes 'sdk/(go|kubernetes-operator|csi-provider|lambda-extension|testdata)/')"
echo "sdk=$(yes 'sdk/(python|ruby|ansible|testdata)/')"
echo "java=$(yes 'sdk/(java|testdata)/')"
echo "dotnet=$(yes 'sdk/(dotnet|testdata)/')"
echo "terraform=$(yes 'sdk/terraform-provider-roll/')"

# The server's jobs, one cargo command each (its caches' keys hold the command). A pull request
# type-checks; the two that link and run rolld's and roll-mcp's tests (6 to 11 minutes) run once,
# in the merge queue.
check='{"name":"check","cargo":"check --locked --tests -p code-control -p rolld -p agent-host -p roll-mcp -p roll-access"}'
rolld='{"name":"rolld","cargo":"test --locked -p rolld -p code-control --bins --test coverage_map"}'
# rolld with every product in front of its gate, route by route and as people and tokens (5 minutes more): only for a change that
# decides who may call what. The timed run on main has it too, for what a product changes in itself.
gate='crates/(roll-auth|roll-access|roll-mcp|roll-accounts)/(src/|Cargo)|crates/rolld/(src/(auth|access|stay|products)\.rs|tests/(auth\.rs|common/))|routes:'
if touched "$gate"; then rolld=${rolld%\}},'"then":"test --locked -p rolld -p code-control --test auth"}'; fi
mcp='{"name":"mcp","cargo":"test --locked -p roll-mcp -p roll-access --lib --test access"}'
if [ "$rust" = false ]; then
  echo "server=[]"
elif [ "$event" = pull_request ]; then
  echo "server=[$check]"
else
  echo "server=[$check,$rolld,$mcp]"
fi
