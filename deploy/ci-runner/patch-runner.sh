#!/bin/sh
# GitHub's runner tells each step where the results service is (ACTIONS_RESULTS_URL), over whatever its
# own environment says. In this image it says so under another name of the same length, so steps have
# the one of the machine: `roll` beside the runner, which keeps the job's cache at roll and
# passes everything else on to GitHub as it came (crates/ci-runner/src/actions/proxy.rs).
#
#   patch-runner.sh Runner.Worker.dll
set -eu
file=$1
# .NET keeps its strings in UTF-16.
wide() { printf %s "$1" | sed 's/./&\\x00/g'; }
from=$(wide ACTIONS_RESULTS_URL)
to=$(wide ACTIONS_RESULTS_ORL)
size=$(wc -c <"$file")
LC_ALL=C grep -qaP "$from" "$file" || { echo "$file doesn't name ACTIONS_RESULTS_URL any more: how does this runner tell its steps?" >&2; exit 1; }
LC_ALL=C sed -i "s/$from/$to/g" "$file"
! LC_ALL=C grep -qaP "$from" "$file"
LC_ALL=C grep -qaP "$to" "$file"
[ "$(wc -c <"$file")" = "$size" ] || { echo "$file changed its size" >&2; exit 1; }
