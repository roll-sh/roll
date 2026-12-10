#!/bin/sh
# check-hba.sh <file>...: fails when an HBA file has a `trust` line. Nothing in a compute is
# trusted: roll's own sessions and every client log in with a password, and the pooler's
# auth_query session with `peer`.
status=0
for f in "$@"; do
  if grep -nEi '^[[:space:]]*[^#[:space:]].*[[:space:]]trust([[:space:]]|$)' "$f"; then
    echo "$f: a trust line" >&2
    status=1
  fi
done
exit "$status"
