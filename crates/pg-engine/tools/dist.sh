#!/bin/sh
# The shipped roll-engine without a profile: `cargo build --profile dist` with the flags of
# tools/dist-flags.sh (HANDOFF "Build flags"). Benchmarks and gates of "plain dist" use this
# build; a bare `cargo build --profile dist` lacks the flags and its loops sit differently.
#
#   crates/pg-engine/tools/dist.sh [more cargo build args]      -> <target>/dist/roll-engine
#
# Runs under tools/heavy.sh. RUSTFLAGS from the environment come first (e.g. -Cprofile-use).
#
# The binaries are shared between worktrees: a dist build is ~50 minutes of fat LTO, and the
# agents measure against the same few bases (origin's heads, landed candidates), each of which
# every one of them built again. A build is kept in $DIST_CACHE (default
# ~/.cache/pg-engine-dist, DIST_CACHE=off: none) under a key of what it was built from, and
# the next call with the same key copies it to <target>/dist/roll-engine instead of building:
#   - the sources as they are in the working tree, committed or not: the trees of crates/,
#     vendor/, Cargo.toml, Cargo.lock, rust-toolchain*, .cargo/ (untracked files that aren't
#     ignored count; docs outside those don't);
#   - rustc (`rustc -vV`), RUSTFLAGS with the flags of dist-flags.sh, CARGO_ENCODED_RUSTFLAGS,
#     CARGO_PROFILE_DIST_*, PG_ICU_DISABLE, PG_ICU_SOURCE, and the extra cargo arguments.
# Two calls with one key build once: the second waits at the key's lock, before it takes a
# heavy slot, and copies. A copied binary takes no slot at all. Never from the cache: a build
# with a profile (-Cprofile-use / -Cprofile-generate in RUSTFLAGS: the profile's bytes aren't in
# the key) and one whose arguments say where or what to build (--target-dir, --target, --bin,
# -p, --profile, --manifest-path).
# The cache keeps binaries only, at most DIST_CACHE_MAX_MB (10240) of them: publishing one
# removes the ones used longest ago. $DIST_CACHE/<key>/meta says what a build was made from.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
export PATH="$HOME/.cargo/bin:$PATH"
. "$HERE/dist-flags.sh"
FLAGS="${RUSTFLAGS:+$RUSTFLAGS }$DIST_RUSTFLAGS"
cd "$ROOT"
OUT=${CARGO_TARGET_DIR:-$ROOT/target}/dist/roll-engine

# What the build is made from, a line a kind: nothing when this call's build isn't cached.
inputs() {
  case ${DIST_CACHE:-} in off | 0) return 0 ;; esac
  case " $FLAGS ${CARGO_ENCODED_RUSTFLAGS:-}" in *profile-use* | *profile-generate*) return 0 ;; esac
  for a in "$@"; do
    case $a in --target-dir* | --target | --target=* | --bin* | -p | --package* | --profile* | --release | --manifest-path*) return 0 ;; esac
  done
  git rev-parse --git-dir >/dev/null 2>&1 || return 0
  # (The working tree's trees through an index of its own: the worktree's index stays as it is.)
  I=$(mktemp) || return 0
  cp "$(git rev-parse --git-path index)" "$I" 2>/dev/null || :
  for p in crates vendor Cargo.toml Cargo.lock rust-toolchain rust-toolchain.toml .cargo; do
    [ -e "$p" ] || continue
    GIT_INDEX_FILE=$I git add -A -- "$p" 2>/dev/null || { rm -f "$I"; return 0; }
  done
  T=$(GIT_INDEX_FILE=$I git write-tree 2>/dev/null) || { rm -f "$I"; return 0; }
  rm -f "$I"
  for p in crates vendor Cargo.toml Cargo.lock rust-toolchain rust-toolchain.toml .cargo; do
    echo "tree $p $(git rev-parse -q --verify "$T:$p" 2>/dev/null || echo -)"
  done
  echo "rustc $(rustc -vV | tr '\n' ' ')"
  echo "rustflags $FLAGS"
  echo "encoded ${CARGO_ENCODED_RUSTFLAGS:-}"
  echo "env $(env | grep -E '^(CARGO_PROFILE_DIST_[A-Z_]*|PG_ICU_DISABLE|PG_ICU_SOURCE)=' | sort | tr '\n' ' ')"
  echo "args $*"
}

# Copy a kept binary to where the build puts it (false: there is none, or it went meanwhile).
take() {
  [ -f "$1/roll-engine" ] || return 1
  mkdir -p "$(dirname "$OUT")"
  cp "$1/roll-engine" "$OUT.cache.$$" 2>/dev/null || { rm -f "$OUT.cache.$$"; return 1; }
  mv -f "$OUT.cache.$$" "$OUT"
  touch "$1/used" 2>/dev/null || :
}

# Keep the build under its key (a rename: a reader sees all of it or none), then bring the
# cache under its size, the binaries used longest ago first, never this one.
publish() {
  tmp=$DIST_CACHE_DIR/.tmp.$$
  rm -rf "$tmp"; mkdir -p "$tmp"
  cp "$OUT" "$tmp/roll-engine"
  { echo "built $(date '+%Y-%m-%d %H:%M:%S') in ${1}s from $ROOT at $(git rev-parse --short=10 HEAD 2>/dev/null || echo ?)"; cat "$DIST_CACHE_DIR/$DIST_KEY.inputs"; } >"$tmp/meta"
  : >"$tmp/used"
  if mv "$tmp" "$DIST_CACHE_DIR/$DIST_KEY" 2>/dev/null; then echo "dist.sh: kept as $DIST_KEY in $DIST_CACHE_DIR" >&2; else rm -rf "$tmp"; fi
  rm -f "$DIST_CACHE_DIR/$DIST_KEY.inputs"
  max=${DIST_CACHE_MAX_KB:-$((${DIST_CACHE_MAX_MB:-10240} * 1024))}
  (
    flock -x 7
    while [ "$(du -sk "$DIST_CACHE_DIR" | cut -f1)" -gt "$max" ]; do
      old=$(ls -tr "$DIST_CACHE_DIR"/*/used 2>/dev/null | grep -v "/$DIST_KEY/used$" | head -1)
      [ -n "$old" ] || break
      echo "dist.sh: cache over ${max} kB, removing $(basename "$(dirname "$old")")" >&2
      rm -rf "$(dirname "$old")"
    done
  ) 7>"$DIST_CACHE_DIR/.prune.lock"
}

if [ -z "${DIST_IN_HEAVY:-}" ]; then
  IN=$(inputs "$@") || IN=
  if [ -n "$IN" ]; then
    DIST_CACHE_DIR=${DIST_CACHE:-$HOME/.cache/pg-engine-dist}
    DIST_KEY=$(printf '%s\n' "$IN" | sha256sum | cut -c1-32)
    mkdir -p "$DIST_CACHE_DIR"
    # (The key's lock, held until this call ends, over the heavy job too: the same build asked
    # for twice is built once. Taken before the heavy slot: a slot is for work, not for waiting.)
    exec 8>"$DIST_CACHE_DIR/$DIST_KEY.lock"
    flock -x 8
    if take "$DIST_CACHE_DIR/$DIST_KEY"; then
      echo "dist.sh: $OUT from the cache ($DIST_KEY: $(head -1 "$DIST_CACHE_DIR/$DIST_KEY/meta" 2>/dev/null))" >&2
      exit 0
    fi
    printf '%s\n' "$IN" >"$DIST_CACHE_DIR/$DIST_KEY.inputs"
    export DIST_KEY DIST_CACHE_DIR
  else
    unset DIST_KEY DIST_CACHE_DIR
  fi
  DIST_IN_HEAVY=1 exec "$HERE/heavy.sh" "$0" "$@"
fi
S=$(date +%s)
# (A build that fails keeps nothing: the next call builds again.)
RUSTFLAGS="$FLAGS" cargo build --profile dist -p pg-engine --bin roll-engine "$@" || {
  rc=$?
  [ -z "${DIST_KEY:-}" ] || rm -f "$DIST_CACHE_DIR/$DIST_KEY.inputs"
  exit $rc
}
[ -z "${DIST_KEY:-}" ] || publish $(($(date +%s) - S))
