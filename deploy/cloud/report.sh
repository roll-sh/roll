#!/usr/bin/env bash
# Keeps one GitHub issue open while production deploys fail (the deploy workflow runs it): a
# failed deploy opens it, or comments on it, with why; the next green deploy closes it.
#
#   report.sh failed <log>   the end of the deploy's log: what deploy.sh printed before rolling back
#   report.sh deployed       close the open issue, if any
#
# Needs GH_TOKEN (issues: write) and the workflow's GITHUB_* variables.
set -euo pipefail

LABEL=deploy-failure
TITLE="Production deploys are failing"
run="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"
commit=${TAG:-$GITHUB_SHA}

# The oldest open one, from the REST list: `gh issue list --label` goes through GitHub's search
# index, which can lag minutes, and a second failure then opened a second issue (#1673, #1674).
open_issue() { gh api "repos/$GITHUB_REPOSITORY/issues?labels=$LABEL&state=open&sort=created&direction=asc&per_page=1" --jq '.[0].number // empty'; }

case "${1:-}" in
  failed)
    log=${2:?the deploy log}
    # What deploy.sh says happened (alarms, breaching minutes, events, stopped nodes); a build
    # that failed before it got there leaves its last lines.
    why=$(sed -n '/deploy: deploy failed; what happened:/,$p' "$log" 2>/dev/null || true)
    [ -n "$why" ] || why=$(tail -n 80 "$log" 2>/dev/null || echo "no log")
    body=$(mktemp)
    {
      how=""
      [ "${JOB_STATUS:-}" != cancelled ] || how=" (cancelled while it ran: its timeout, or a person)"
      echo "The deploy of \`$commit\` failed$how and production still runs the previous build: $run"
      echo
      echo '```'
      # An issue body holds 65,536 characters.
      tail -c 60000 <<<"$why"
      echo '```'
      echo
      echo "\`deploy/cloud/deploy.sh status\` shows what's live; \`deploy/cloud/deploy.sh diagnose\` (or the deploy workflow run by hand with \`diagnose\`) reads more. The next green deploy closes this issue."
    } >"$body"
    gh label create "$LABEL" --repo "$GITHUB_REPOSITORY" --color B60205 --description "Production deploys are failing (opened by the deploy workflow)" >/dev/null 2>&1 || true
    n=$(open_issue)
    if [ -n "$n" ]; then
      gh issue comment "$n" --repo "$GITHUB_REPOSITORY" --body-file "$body"
    else
      gh issue create --repo "$GITHUB_REPOSITORY" --title "$TITLE" --label "$LABEL" --body-file "$body"
    fi
    ;;
  deployed)
    n=$(open_issue)
    [ -n "$n" ] || exit 0
    # Builds and deploys are separate jobs, so an older commit's deploy can finish after a newer
    # one failed. Close only when what went out contains every commit the issue says failed.
    # shellcheck disable=SC2016 # a jq program, backticks included
    failed=$(gh issue view "$n" --repo "$GITHUB_REPOSITORY" --json body,comments \
      --jq '[.body, .comments[].body] | .[] | capture("The deploy of `(?<c>[0-9a-f]{40})` failed"; "g") | .c' | sort -u)
    missing=()
    for c in $failed; do
      status=$(gh api "repos/$GITHUB_REPOSITORY/compare/$c...$commit" --jq .status 2>/dev/null || echo unknown)
      case "$status" in ahead | identical) ;; *) missing+=("$c") ;; esac
    done
    if (( ${#missing[@]} > 0 )); then
      list=""
      for c in "${missing[@]}"; do list+="\`$c\` "; done
      gh issue comment "$n" --repo "$GITHUB_REPOSITORY" --body "Deployed \`$commit\` ($run), but it doesn't contain ${list}which failed: this issue stays open until a deploy that does."
    else
      gh issue close "$n" --repo "$GITHUB_REPOSITORY" --comment "Deployed \`$commit\`, which contains every commit that failed here: $run"
    fi
    ;;
  *)
    sed -n '2,8p' "$0" >&2
    exit 2
    ;;
esac
