#!/bin/sh
# Delete a pg-engine build but for its dependencies, where you would delete the whole target
# directory (the disk rules; the end of a batch train):
#
#   crates/pg-engine/tools/build-prune.sh [<target directory>]
#   crates/pg-engine/tools/build-prune.sh --stale [<hours>] [<target directory>]
#
# (default $CARGO_TARGET_DIR, else this checkout's target/). The next build then compiles
# pg-engine and the crates it takes by path, not the ~265 crates the lock file pins: those were
# 9 to 15 minutes of a build from nothing at heavy.sh's 2 jobs, and ICU4C's build from source
# with them. Gone after it: pg-engine in every profile (lib, test binaries, roll-engine,
# incremental caches), pg-icu, pg-snowball and vendor/crossbeam-skiplist (`cargo clean -p`), the
# shipped build's directory (dist), examples. Kept: the dependencies' libraries (about 0.6 GB a
# profile) and target/icu4c (53 MB). cargo builds a kept dependency again when its version,
# features, flags or the compiler change.
# If the clean fails, anything of pg-engine is left, or what stays is over BUILD_PRUNE_MAX_MB
# (default 4096: old versions beside new ones), the whole directory goes. Prints which.
# Nothing is touched, exit 3, while a cargo builds in the directory (it holds
# <target>/<profile>/.cargo-lock).
# BUILD_PRUNE_ROOT: the checkout whose Cargo.toml names the packages (default this script's).
#
# --stale, while you work: only the incremental caches no build has written for <hours>
# (default 6) go. The live ones stay: with them the engine builds again after an edit in a
# minute or two at 2 jobs (116 s the lib and three harnesses, 121 s the lib's tests and five
# test binaries, after a one-line edit), without them in 10 to 14 minutes each. They are 2.5 GB
# for the lib and 2.5 GB for the lib's tests in a profile and do not grow (rustc keeps a
# crate's last session); what does grow is the caches of builds no longer made (another
# feature set, old flags), which this removes.
set -u
ROOT=${BUILD_PRUNE_ROOT:-$(cd "$(dirname "$0")/../../.." && pwd)}
STALE=
if [ "${1:-}" = --stale ]; then
  STALE=6; shift
  case ${1:-} in ''|*[!0-9]*) ;; *) STALE=$1; shift ;; esac
fi
T=${1:-${CARGO_TARGET_DIR:-$ROOT/target}}
[ -d "$T" ] || { echo "build-prune: no $T"; exit 0; }
T=$(cd "$T" && pwd)
for l in "$T"/*/.cargo-lock; do
  [ -f "$l" ] || continue
  flock -n "$l" true || { echo "build-prune: a cargo is building in $T (${l#"$T"/}): nothing done"; exit 3; }
done
if [ -n "$STALE" ]; then
  gone=0 kept=0
  for d in "$T"/*/incremental/*/; do
    [ -d "$d" ] || continue
    mb=$(du -sm "$d" | cut -f1)
    if [ -z "$(find "$d" -type f -mmin "-$((STALE * 60))" -print -quit)" ]; then rm -rf "$d"; gone=$((gone + mb)); else kept=$((kept + mb)); fi
  done
  echo "build-prune: $T incremental caches: $gone MB not written for $STALE h removed, $kept MB kept"
  exit 0
fi
export PATH="$HOME/.cargo/bin:$PATH"
before=$(du -sm "$T" | cut -f1)
if (
  cd "$ROOT" && export CARGO_TARGET_DIR="$T" &&
  for prof in dev verify verify-checked verify-power; do
    [ -d "$T/$(echo $prof | sed 's/^dev$/debug/')" ] || continue
    cargo clean -q -p pg-engine -p pg-icu -p pg-snowball -p crossbeam-skiplist --profile $prof || exit 1
  done
); then
  # (The shipped build's flags name a profile file: nothing of it to keep.)
  rm -rf "$T/dist" "$T/tmp" "$T"/*/incremental "$T"/*/examples
  # No library or test binary of pg-engine is left (dependencies leave no executable in deps/
  # but a proc macro's .so), and the rest is within the cap.
  after=$(du -sm "$T" | cut -f1)
  if [ -z "$(find "$T" -name 'libpg_engine*' -o -name 'pg_engine-*' | head -1)" ] &&
    [ -z "$(find "$T"/*/deps -maxdepth 1 -type f -perm -u+x ! -name '*.so' 2>/dev/null | head -1)" ] &&
    [ "$after" -le "${BUILD_PRUNE_MAX_MB:-4096}" ]; then
    echo "build-prune: $T $before MB -> $after MB (dependencies kept)"
    exit 0
  fi
fi
rm -rf "$T"
echo "build-prune: $T $before MB -> removed"
