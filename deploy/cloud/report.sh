#!/usr/bin/env bash
# Keeps one GitHub issue open while production deploys fail (the deploy workflow runs it): a
# failed deploy opens it, or comments on it, with why; the next green deploy closes it.
#
#   report.sh failed <log>   the end of the deploy's log: what deploy.sh printed before rolling back
#   report.sh deployed       close the open issue, if any
#   report.sh builder <up|down|stuck>
#                            the fleet builder's own issue: open while it's down, closed once a
#                            deploy took its image
#
# Needs GH_TOKEN (issues: write) and the workflow's GITHUB_* variables.
set -euo pipefail

LABEL=deploy-failure
TITLE="Production deploys are failing"
run="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"
commit=${TAG:-$GITHUB_SHA}

# The oldest open one, from the REST list: `gh issue list --label` goes through GitHub's search
# index, which can lag minutes, and a second failure then opened a second issue (#1673, #1674).
open_issue() { retry gh api "repos/$GITHUB_REPOSITORY/issues?labels=$LABEL&state=open&sort=created&direction=asc&per_page=1" --jq '.[0].number // empty'; }

# GitHub's API fails now and then ("GraphQL: Something went wrong while executing your query"):
# a call gets four tries, 5, 10 and 15 s apart. ec062e0a2's green deploy failed on one (2026-12-11).
RETRY_PAUSE=${RETRY_PAUSE:-5}
retry() {
  local n
  for n in 1 2 3; do
    "$@" && return 0
    echo "report.sh: GitHub said no (try $n of 4): $1 $2; again in $(( n * RETRY_PAUSE ))s" >&2
    sleep $(( n * RETRY_PAUSE ))
  done
  "$@"
}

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
      retry gh issue comment "$n" --repo "$GITHUB_REPOSITORY" --body-file "$body"
    else
      # A create that failed may have made the issue all the same: look before trying again.
      create_issue() { gh issue create --repo "$GITHUB_REPOSITORY" --title "$TITLE" --label "$LABEL" --body-file "$body"; }
      create_issue || { sleep "$RETRY_PAUSE"; [ -n "$(open_issue)" ] || retry create_issue; }
    fi
    ;;
  deployed)
    # A deploy that went out is green whatever GitHub says: a report that still fails after its
    # retries leaves the issue open for the next green deploy to close, and says so. Run as its own
    # process so `set -e` holds inside (it's off in anything whose status is tested).
    if ! "$0" deployed-strict; then
      echo "::warning::couldn't close the deploy-failure issue (GitHub's API); the next green deploy closes it"
    fi
    ;;
  deployed-strict)
    n=$(open_issue)
    [ -n "$n" ] || exit 0
    # Builds and deploys are separate jobs, so an older commit's deploy can finish after a newer
    # one failed. Close only when what went out contains every commit the issue says failed.
    # shellcheck disable=SC2016 # a jq program, backticks included
    failed=$(retry gh issue view "$n" --repo "$GITHUB_REPOSITORY" --json body,comments \
      --jq '[.body, .comments[].body] | .[] | capture("The deploy of `(?<c>[0-9a-f]{40})` failed"; "g") | .c' | sort -u)
    missing=()
    for c in $failed; do
      status=$(retry gh api "repos/$GITHUB_REPOSITORY/compare/$c...$commit" --jq .status 2>/dev/null || echo unknown)
      case "$status" in ahead | identical) ;; *) missing+=("$c") ;; esac
    done
    if (( ${#missing[@]} > 0 )); then
      list=""
      for c in "${missing[@]}"; do list+="\`$c\` "; done
      retry gh issue comment "$n" --repo "$GITHUB_REPOSITORY" --body "Deployed \`$commit\` ($run), but it doesn't contain ${list}which failed: this issue stays open until a deploy that does."
    else
      retry gh issue close "$n" --repo "$GITHUB_REPOSITORY" --comment "Deployed \`$commit\`, which contains every commit that failed here: $run"
    fi
    ;;
  builder)
    LABEL=fleet-builder
    n=$(open_issue)
    case "${2:-}" in
      up) [ -z "$n" ] || retry gh issue close "$n" --repo "$GITHUB_REPOSITORY" --comment "The fleet builder published an image a deploy took: $run" ;;
      down | stuck)
        # Said once: the next deploys try it again by themselves.
        [ -z "$n" ] || exit 0
        why="It doesn't run, and neither starting it nor making another worked."
        [ "$2" != stuck ] || why="It runs but published nothing while GitHub built the whole image, so the deploy stopped it; the next one starts it again."
        gh label create "$LABEL" --repo "$GITHUB_REPOSITORY" --color B60205 --description "The fleet builder is down (opened by the deploy workflow)" >/dev/null 2>&1 || true
        retry gh issue create --repo "$GITHUB_REPOSITORY" --title "The fleet builder is down: deploys build on GitHub" --label "$LABEL" \
          --body "$why Deploys still go out, built on GitHub's runner, which takes up to half an hour: $run

deploy/cloud/README.md, \"Fleet builder\", says how to look at it and replace it. The next deploy that takes its image closes this issue."
        ;;
      *) echo "report.sh builder up, down or stuck" >&2; exit 2 ;;
    esac
    ;;
  *)
    sed -n '2,11p' "$0" >&2
    exit 2
    ;;
esac
