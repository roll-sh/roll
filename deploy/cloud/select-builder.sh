#!/usr/bin/env bash
# Runs on GitHub before the build is queued. A label alone is public and grants no isolation.
set -euo pipefail

eligible() {
  [[ $GITHUB_REPOSITORY == roll-sh/roll && $GITHUB_REF == refs/heads/main &&
    ( $GITHUB_EVENT_NAME == push || $GITHUB_EVENT_NAME == workflow_dispatch ) &&
    ${DEPLOY_RUNNER_GROUP_ID:-} =~ ^[0-9]+$ && -n ${GH_TOKEN:-} ]] || return 1
  local group="orgs/roll-sh/actions/runner-groups/$DEPLOY_RUNNER_GROUP_ID"
  gh api "$group" | jq -e '
    .name == "roll-production-build" and .visibility == "selected" and
    .allows_public_repositories == true and .restricted_to_workflows == true and
    .selected_workflows == ["roll-sh/roll/.github/workflows/deploy.yml@refs/heads/main"]
  ' >/dev/null || return 1
  gh api "$group/repositories" | jq -e '
    .total_count == 1 and .repositories[0].full_name == "roll-sh/roll"
  ' >/dev/null || return 1
  gh api "$group/runners" | jq -e '
    .total_count == 1 and (.runners[0] |
      .status == "online" and .os == "linux" and any(.labels[]; .name == "roll-fleet-amd64"))
  ' >/dev/null
}

if eligible; then
  echo 'runner={"group":"roll-production-build","labels":"roll-fleet-amd64"}'
else
  echo 'runner="ubuntu-24.04-arm"'
fi
