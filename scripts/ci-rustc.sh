#!/usr/bin/env bash
# rustc for roll's own crates in the merge gate's server jobs (RUSTC_WORKSPACE_WRAPPER in
# .github/workflows/ci.yml): the same compiler, reading and checking a crate on several threads.
# code-control and rolld are each one crate that everything waits for, so a job spent most of its
# time on one core of four (docs/code/ci-next.md, 6.2).
#
# The option is unstable, so RUSTC_BOOTSTRAP is on for these crates, with every unstable language
# feature still refused: what passes here builds with a plain stable rustc. Crates from a registry
# never see it (their build scripts look for it and would build differently).
#
# A compiler that crashes with it (exit 101, or a signal) or hasn't ended after 10 minutes (stuck:
# the longest crate takes about 3) runs again without it. An error in the code exits 1 and stands.
set -uo pipefail

rustc=$1
shift
# Cargo asks what the compiler is through the wrapper too: that answer must be the plain one's.
crate=
for a in "$@"; do [ "$a" = --crate-name ] && crate=1; done
if [ -z "$crate" ] || [[ " $* " == *" --crate-name ___ "* ]]; then
  exec "$rustc" "$@"
fi
limit=
command -v timeout > /dev/null && limit="timeout -k 10 ${ROLL_RUSTC_LIMIT_S:-600}"
# shellcheck disable=SC2086
RUSTC_BOOTSTRAP=1 $limit "$rustc" "$@" -Zthreads=4 -Zallow-features=
code=$?
if [ "$code" -ge 101 ]; then
  echo "scripts/ci-rustc.sh: rustc ended with $code on several threads: again on one" >&2
  exec "$rustc" "$@"
fi
exit "$code"
