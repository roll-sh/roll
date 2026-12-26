#!/bin/sh
# GitHub's runner runs this before a job's first step. The steps have ACTIONS_RESULTS_URL from the
# runner's environment (`ci_runner::actions`); a container action has only what the job's own
# environment says, so it's said there too: Docker's builds use the cache as well.
[ -z "${ACTIONS_RESULTS_URL:-}" ] || echo "ACTIONS_RESULTS_URL=$ACTIONS_RESULTS_URL" >>"$GITHUB_ENV"
