#!/usr/bin/env bash
# The merge gate's server jobs (.github/workflows/ci.yml, `server`): roll's own crates' build
# units, carried from a main run to pull requests. rust-cache keeps only the registry's crates,
# and a fresh checkout makes every file newer than any artifact, so without this each pull request
# compiles all of rolld's ~100 crates again (about 13 minutes).
#
#   ci-workspace-cache.sh restore
#     After actions/cache/restore put ws-cache/ back: moves its units into target/, then dates
#     every tracked file (and directory) before the artifacts, and every path that differs from the
#     commit they were built from (`base`) now, so cargo rebuilds exactly what changed since and
#     what depends on it. Nothing restored, or the base not fetchable: every file stays new and
#     cargo rebuilds roll's crates, which is slow but never wrong.
#
#   ci-workspace-cache.sh keep '<cargo args>'...
#     After a green build on main: asks cargo (again, all fresh now) which units each command used,
#     deletes roll's other units (built from an older commit, they'd look current once the tree is
#     dated to this one), and moves the rest to ws-cache/ with this commit as their base, for
#     actions/cache/save.
set -euo pipefail

# A runner's checkout only: it redates every file, and a --depth fetch makes a full clone shallow
# (in a worktree, every worktree's repository).
if [ "${GITHUB_ACTIONS:-}" != true ]; then
  echo "$0 runs in GitHub Actions only" >&2
  exit 2
fi

build=target/debug/build
old=200001010000 # touch -t: before any artifact

# roll's own packages: the workspace's and the vendored ones (vendor/), everything not from a registry.
local_packages() { cargo metadata --format-version 1 --locked | jq -r '.packages[] | select(.source == null) | .name'; }

case "${1:-}" in
restore)
  if [ ! -f ws-cache/base ]; then
    echo "no units restored: cargo builds roll's crates"
    exit 0
  fi
  base=$(cat ws-cache/base)
  # Renames, not copies: target/debug/build/<package>/<hash>/ is one unit.
  mkdir -p "$build"
  for p in ws-cache/build/*/; do
    [ -d "$p" ] || continue
    p=${p%/}
    mkdir -p "$build/${p##*/}"
    for u in "$p"/*/; do
      [ -d "$u" ] || continue
      u=${u%/}
      rm -rf "$build/${p##*/}/${u##*/}"
      mv "$u" "$build/${p##*/}/"
    done
  done
  rm -rf ws-cache
  if ! git fetch -q --no-tags --depth=1 origin "$base"; then
    echo "base $base not fetchable: cargo builds roll's crates"
    exit 0
  fi
  git diff --no-renames --name-only -z "$base" HEAD > "$RUNNER_TEMP/changed"
  # Everything tracked, and every directory (a build script may watch one), before the artifacts.
  git ls-files -z | xargs -0 touch -h -c -t "$old"
  find . -path ./target -prune -o -path ./.git -prune -o -type d -print0 | xargs -0 touch -c -t "$old"
  # What changed since the base, and the directories holding it, now.
  now=$(date +%Y%m%d%H%M.%S)
  while IFS= read -r -d '' f; do
    if [ -e "$f" ] || [ -L "$f" ]; then touch -h -c -t "$now" "$f"; fi
    d=$f
    while [[ $d == */* ]]; do
      d=${d%/*}
      if [ -d "$d" ]; then touch -c -t "$now" "$d"; fi
    done
  done < "$RUNNER_TEMP/changed"
  echo "roll's units from $base; $(tr -cd '\0' < "$RUNNER_TEMP/changed" | wc -c) paths changed since"
  ;;
keep)
  shift
  used="$RUNNER_TEMP/units-used"
  : > "$used"
  for args in "$@"; do
    # shellcheck disable=SC2086 # the arguments are words
    set -- $args
    sub=$1
    shift
    extra=()
    [ "$sub" = test ] && extra=(--no-run)
    # Every unit the command needs, fresh or not, names a file under its unit directory:
    # target/debug/build/<package>/<hash>/… (a build script's run names its out_dir).
    cargo "$sub" "$@" "${extra[@]}" --message-format=json \
      | jq -r 'select(.reason == "compiler-artifact" or .reason == "build-script-executed")
               | ((.filenames // []) + [.out_dir // empty])[]' \
      | sed -n "s#^$PWD/\\($build/[^/]*/[^/]*\\)/.*#\\1#p" >> "$used"
  done
  sort -u -o "$used" "$used"
  rm -rf ws-cache
  kept=0
  while read -r m; do
    for u in "$build/$m"/*/; do
      [ -d "$u" ] || continue
      u=${u%/}
      if grep -qxF "$u" "$used"; then
        mkdir -p "ws-cache/build/$m"
        mv "$u" "ws-cache/build/$m/"
        kept=$((kept + 1))
      else
        rm -rf "$u"
      fi
    done
  done < <(local_packages)
  echo "$GITHUB_SHA" > ws-cache/base
  echo "kept $kept units of roll's crates ($(du -sh ws-cache | cut -f1)) built from $GITHUB_SHA"
  ;;
*)
  echo "usage: $0 restore | keep '<cargo args>'..." >&2
  exit 2
  ;;
esac
