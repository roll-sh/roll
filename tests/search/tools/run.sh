#!/usr/bin/env bash
# The tools matrix (run.py): Kibana, OpenSearch Dashboards, Grafana and the log shippers
# against roll search, each in Docker. `tests/search/tools/run.sh [tool…]`.
set -euo pipefail
cd "$(dirname "$0")"
if ! docker info >/dev/null 2>&1; then
  if command -v sg >/dev/null && sg docker -c 'docker info' >/dev/null 2>&1; then
    export ROLL_TOOLS_SG=1
  else
    echo "tools: Docker is not available" >&2
    exit 1
  fi
fi
exec python3 -I run.py "$@"
