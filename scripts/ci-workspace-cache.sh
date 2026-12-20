#!/usr/bin/env bash
# The merge gate's server jobs (.github/workflows/ci.yml, `server`): roll's own crates' build
# units, carried from a main run to pull requests. rust-cache keeps only the registry's crates,
# and a fresh checkout makes every workspace file newer than any artifact, so without this each
# pull request compiles all of rolld's ~100 crates again.
#
#   ci-workspace-cache.sh restore
#     After actions/cache/restore put ws-cache/units.tar back: unpacks it into target/, then dates
#     every tracked file (and directory) before the artifacts and every path that differs from the
#     commit they were built from (`base`) now, so cargo rebuilds exactly what changed since and
#     what depends on it. Nothing restored, or the base not fetchable: every file stays new and
#     cargo rebuilds the workspace, which is slow but never wrong.
#
#   ci-workspace-cache.sh keep '<cargo args>'...
#     After a green build on main: asks cargo (again, now all fresh) which units each command used,
#     deletes roll's other units (they were built from an older commit, and dating the
#     tree to this one would make them look current), and packs the rest with this commit as
#     their base into ws-cache/units.tar for actions/cache/save.
set -euo pipefail

build=target/debug/build
old=200001010000 # touch -t: before any artifact

# roll's own packages: the workspace's and the vendored ones (vendor/), everything not from a registry.
local_packages() { cargo metadata --format-version 1 --locked | jq -r '.packages[] | select(.source == null) | .name'; }

case "${1:-}" in
restore)
  tar=ws-cache/units.tar
  if [ ! -f "$tar" ]; then
    echo "no workspace units restored: cargo builds the workspace"
    exit 0
  fi
  tar -xf "$tar"
  rm -rf ws-cache
  base=$(cat target/ws-base 2>/dev/null || true)
  if [ -z "$base" ] || ! git fetch -q --no-tags --depth=1 origin "$base"; then
    echo "base $base not fetchable: cargo builds the workspace"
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
  echo "workspace units from $base; $(tr -cd '\0' < "$RUNNER_TEMP/changed" | wc -c) paths changed since"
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
  units=()
  while read -r m; do
    for u in "$build/$m"/*/; do
      [ -d "$u" ] || continue
      u=${u%/}
      if grep -qxF "$u" "$used"; then units+=("$u"); else rm -rf "$u"; fi
    done
  done < <(local_packages)
  echo "$GITHUB_SHA" > target/ws-base
  mkdir -p ws-cache
  tar -cf ws-cache/units.tar target/ws-base "${units[@]}"
  echo "kept ${#units[@]} workspace units ($(du -sh ws-cache/units.tar | cut -f1)) built from $GITHUB_SHA"
  ;;
*)
  echo "usage: $0 restore | keep '<cargo args>'..." >&2
  exit 2
  ;;
esac
