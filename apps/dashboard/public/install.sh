#!/bin/sh
# Install the roll CLI (`roll`, which brings `roll agent`) from the GitHub releases of roll-sh/roll:
#
#   curl -fsSL https://roll.sh/install.sh | sh
#
# It picks the build for this OS and CPU, checks it against the release's SHA256SUMS, and puts
# `roll` in ~/.local/bin. With `--with-rolld` (or ROLL_INSTALL_ROLLD=1) it puts the roll daemon,
# `rolld`, next to it too (Linux, and macOS on Apple silicon), checked the same way; never without
# one of them:
#
#   curl -fsSL https://roll.sh/install.sh | sh -s -- --with-rolld
#
# A new release has the CLI first and rolld some time later, since rolld takes longer to build:
# until it's there, `--with-rolld` installs nothing and names the newest release before it that has
# both.
#
# Given an install code from "Connect your computer" in the dashboard (`rli_…`, good once for 15
# minutes), it also connects this computer to roll and keeps the agent running in the background:
# it exchanges the code for this machine's token (`roll agent login`, kept in
# ~/.config/roll/agent.json, 0600) and installs the agent as a service of this user, started at
# login and after a crash (`roll agent service install`: launchd on macOS, systemd on Linux; no sudo):
#
#   curl -fsSL https://roll.sh/install.sh | sh -s -- rli_… --api https://your-roll
#
# Run again, it updates roll to the newest release. An agent that's running keeps the roll it
# started with until it restarts, and this script says how: it never stops somebody's work.
#
# Settings (environment):
#   ROLL_VERSION        a release tag (`cli-v0.2.0`) or version (`0.2.0`); default: the newest cli-v* release
#                       that isn't a prerelease or a draft (a prerelease installs only when named here)
#   ROLL_INSTALL_DIR    where to put `roll` (and `rolld`) (default: ~/.local/bin)
#   ROLL_INSTALL_ROLLD  1: install `rolld` too, as `--with-rolld` does
#   ROLL_AGENT_CODE     an install code, as the `rli_…` argument
#   ROLL_API_URL        the roll to connect to, as `--api`
#   ROLL_RELEASES       where releases are downloaded from (default: https://github.com/roll-sh/roll/releases)
#   ROLL_RELEASES_API   where the list of releases is read from (default: GitHub's API for roll-sh/roll); with
#                       ROLL_VERSION and a mirror in ROLL_RELEASES, it's read only when this is set
#   ROLL_VERIFY         auto (default): also check each download's build provenance with
#                       `gh attestation verify` when gh is installed and logged in, and say how
#                       to check it when it isn't; attestation: refuse to install without that
#                       check; checksum: SHA256SUMS only
#
# SHA256SUMS (rolld's: SHA256SUMS.rolld) comes from the same release as the downloads, so it catches a broken download, not a
# replaced release. The attestation does: the release workflow signs one for every asset with its
# own GitHub identity, and GitHub keeps it outside the release.
set -eu

REPO=roll-sh/roll
RELEASES=${ROLL_RELEASES:-https://github.com/$REPO/releases}
API=${ROLL_RELEASES_API:-https://api.github.com/repos/$REPO/releases}
DIR=${ROLL_INSTALL_DIR:-$HOME/.local/bin}

say() { printf 'roll: %s\n' "$*" >&2; }
die() { say "$*"; exit 1; }

rolld=${ROLL_INSTALL_ROLLD:-0}
case "$rolld" in
  0 | "") rolld=0 ;;
  1) ;;
  *) die "ROLL_INSTALL_ROLLD is 1 (install rolld too) or 0, not $rolld" ;;
esac
verify=${ROLL_VERIFY:-auto}
case "$verify" in
  auto | attestation | checksum) ;;
  *) die "ROLL_VERIFY is auto, attestation or checksum, not $verify" ;;
esac
code=${ROLL_AGENT_CODE:-}
api=${ROLL_API_URL:-}
while [ $# -gt 0 ]; do
  case "$1" in
    --with-rolld) rolld=1 ;;
    --api) [ $# -ge 2 ] || die "--api needs the roll's URL"; api=$2; shift ;;
    --api=*) api=${1#--api=} ;;
    rli_*) code=$1 ;;
    *) die "unknown option $1 (the options are --with-rolld, --api <url>, and an install code rli_… from the dashboard)" ;;
  esac
  shift
done
case "$code" in
  "" | rli_*) ;;
  *) die "ROLL_AGENT_CODE isn't an install code (rli_…)" ;;
esac

fetch() { # url → file
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --retry 3 -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$2" "$1"
  else
    die "needs curl or wget"
  fi
}

case "$(uname -s)" in
  Linux) os=unknown-linux-gnu ;;
  Darwin) os=apple-darwin ;;
  *) die "no build for $(uname -s) yet: build it from source (cargo install --git https://github.com/$REPO roll-cli)" ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) die "no build for $(uname -m) yet" ;;
esac
# A Rosetta shell on Apple silicon reports x86_64: take the native build.
if [ "$os" = apple-darwin ] && [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
  arch=aarch64
fi
target=$arch-$os
if [ "$rolld" = 1 ] && [ "$target" = x86_64-apple-darwin ]; then
  die "rolld has no Intel macOS build: build it from a clone (cargo build --release -p rolld; docs/secrets/getting-started.md, step 0), or run this without --with-rolld for the CLI alone"
fi

tmp=$(mktemp -d 2>/dev/null || mktemp -d -t roll)
trap 'rm -rf "$tmp"' EXIT INT TERM

tag=${ROLL_VERSION:-}
case "$tag" in
  "") ;;
  cli-v*) ;;
  v*) tag=cli-$tag ;;
  *) tag=cli-v$tag ;;
esac
# The release list (newest first) as `tag draft prerelease` lines. Each release's flags follow its
# tag_name in GitHub's answer; a flag that comes first, twice, or not at all means it can't be read.
releases() { # url → lines
  fetch "$1?per_page=50" "$tmp/releases.json" || return 1
  grep -oE '"(tag_name|draft|prerelease)": *("[^"]*"|true|false)' "$tmp/releases.json" | sed 's/^"\([a-z_]*\)": *"*\([^"]*\)"*$/\1 \2/' |
    awk 'function flush() { if (t != "") { if (d == "" || p == "") bad = 1; print t, d, p } }
         $1 == "tag_name" { flush(); t = $2; d = ""; p = ""; next }
         $1 == "draft" { if (t == "" || d != "") bad = 1; d = $2; next }
         $1 == "prerelease" { if (t == "" || p != "") bad = 1; p = $2; next }
         END { flush(); if (bad) exit 3 }'
}
list=
if [ -z "$tag" ]; then
  list=$(releases "$API") || die "couldn't list the releases of $REPO"
  tag=$(printf '%s\n' "$list" | awk '$1 ~ /^cli-v/ && $2 == "false" && $3 == "false" { print $1; exit }')
  [ -n "$tag" ] || die "no cli-v* release of $REPO yet that isn't a prerelease (name one with ROLL_VERSION)"
elif [ -n "${ROLL_RELEASES_API:-}" ] || [ "$RELEASES" = "https://github.com/$REPO/releases" ]; then
  # Named: it installs whatever it is, saying so when it's a prerelease (best effort: a list that
  # can't be read says nothing).
  if list=$(releases "$API" 2>/dev/null) && [ "$(printf '%s\n' "$list" | awk -v t="$tag" '$1 == t { print $3; exit }')" = true ]; then
    say "$tag is a prerelease; installing it because ROLL_VERSION names it"
  fi
fi

bins=roll
[ "$rolld" = 0 ] || bins="roll rolld"
say "installing $tag ($bins) for $target into $DIR"
fetch "$RELEASES/download/$tag/SHA256SUMS" "$tmp/SHA256SUMS" || die "couldn't download the checksums of $tag"

# The checksum a file of them has for an asset, if it lists it.
listed() { # sums file, asset → sha256
  awk -v f="$2" '$2 == f || $2 == "*" f { print $1 }' "$1"
}
# Whether a file that couldn't be fetched isn't there, rather than out of reach.
gone() { # url
  case "$1" in file://*) [ ! -e "${1#file://}" ]; return ;; esac
  if command -v curl >/dev/null 2>&1; then
    [ "$(curl -sL -o /dev/null -w '%{http_code}' "$1" 2>/dev/null)" = 404 ]
  else
    wget -S --spider "$1" 2>&1 | grep -q ' 404 '
  fi
}
# A release's checksums of rolld for this machine: 0 with them in the file, 1 when the release has
# no rolld (yet), 2 when that can't be told. They're in SHA256SUMS.rolld, which the release gets
# last, once everything it lists is there; in cli-v0.0.1, in SHA256SUMS.
rolld_sums() { # tag, file
  for f in SHA256SUMS.rolld SHA256SUMS; do
    if fetch "$RELEASES/download/$1/$f" "$2" 2>/dev/null; then
      [ -z "$(listed "$2" "rolld-$target.tar.gz")" ] || return 0
    elif ! gone "$RELEASES/download/$1/$f"; then
      return 2
    fi
  done
  return 1
}
if [ "$rolld" = 1 ]; then
  has=0
  rolld_sums "$tag" "$tmp/SHA256SUMS.rolld" || has=$?
  [ "$has" != 2 ] || die "couldn't download the checksums of $tag's rolld"
  if [ "$has" = 1 ]; then
    # The releases before it, newest first; a few are enough.
    for older in $(printf '%s\n' "$list" | awk -v t="$tag" 'seen && $1 ~ /^cli-v/ && $2 == "false" && $3 == "false" { print $1; if (++n == 5) exit } $1 == t { seen = 1 }'); do
      if rolld_sums "$older" "$tmp/older"; then
        die "$tag's rolld is still being built, so nothing was installed. Try again later, or take roll and rolld of $older, the newest release before it that has both: curl -fsSL https://roll.sh/install.sh | ROLL_VERSION=$older sh -s -- --with-rolld"
      fi
    done
    die "$tag's rolld is still being built, so nothing was installed. Try again later, or run this without --with-rolld for the CLI alone"
  fi
fi

# Checks a download's build provenance: made by release-cli.yml in roll-sh/roll, from this very
# tag (so an older genuine build re-uploaded under a newer tag fails), on GitHub's runners. Only for
# GitHub's own releases (a mirror in ROLL_RELEASES serves the same bytes; check them there).
attested=0
attest() {
  [ "$verify" != checksum ] || return 0
  if [ "$RELEASES" != "https://github.com/$REPO/releases" ] && [ "$verify" = auto ]; then
    return 0
  fi
  if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
    gh attestation verify "$1" --repo "$REPO" --signer-workflow "$REPO/.github/workflows/release-cli.yml" \
      --source-ref "refs/tags/$tag" --deny-self-hosted-runners >/dev/null 2>&1 \
      || die "$(basename "$1") has no build provenance from $REPO's release workflow at $tag (gh attestation verify failed): not installing it"
    attested=1
  elif [ "$verify" = attestation ]; then
    die "ROLL_VERIFY=attestation needs gh, logged in (gh auth login), to check $(basename "$1")'s build provenance"
  fi
}

# Downloads `<bin>-<target>.tar.gz`, checks it against its checksum file and unpacks its one binary into
# $tmp/<bin>/. Every download is checked before anything is installed.
unpack() { # bin, sums file
  asset=$1-$target.tar.gz
  want=$(listed "$tmp/$2" "$asset")
  [ -n "$want" ] || die "$tag has no $asset ($2 doesn't list it)"
  fetch "$RELEASES/download/$tag/$asset" "$tmp/$asset" || die "couldn't download $asset of $tag"
  if command -v sha256sum >/dev/null 2>&1; then
    have=$(sha256sum "$tmp/$asset" | awk '{ print $1 }')
  elif command -v shasum >/dev/null 2>&1; then
    have=$(shasum -a 256 "$tmp/$asset" | awk '{ print $1 }')
  else
    die "needs sha256sum or shasum to check the download"
  fi
  [ "$have" = "$want" ] || die "$asset doesn't match its checksum (got $have, want $want): not installing it"
  attest "$tmp/$asset"
  mkdir "$tmp/$1"
  tar -xzf "$tmp/$asset" -C "$tmp/$1"
  [ -f "$tmp/$1/$1" ] || die "$asset has no $1 binary"
  chmod 755 "$tmp/$1/$1"
}
unpack roll SHA256SUMS
[ "$rolld" = 0 ] || unpack rolld SHA256SUMS.rolld
if [ "$attested" = 1 ]; then
  say "checked against SHA256SUMS and the build provenance of $REPO's release workflow"
elif [ "$verify" = auto ] && [ "$RELEASES" = "https://github.com/$REPO/releases" ]; then
  say "checked against SHA256SUMS only: with gh logged in, this script also checks build provenance (or download the tarball and run gh attestation verify <file> --repo $REPO)"
elif [ "$verify" != attestation ]; then
  say "checked against SHA256SUMS only (build provenance not checked: ROLL_VERIFY=$verify, from $RELEASES)"
fi

mkdir -p "$DIR"
had=
[ ! -x "$DIR/roll" ] || had=$("$DIR/roll" --version 2>/dev/null || echo roll)
for b in $bins; do
  # Moved into place in one step, so a running `roll agent up` (or rolld) keeps its old binary
  # until it restarts.
  mv -f "$tmp/$b/$b" "$DIR/$b.new"
  mv -f "$DIR/$b.new" "$DIR/$b"
  now=$("$DIR/$b" --version 2>/dev/null || echo "$b")
  if [ "$b" = roll ] && [ -n "$had" ] && [ "$had" != "$now" ]; then
    say "updated $had to $now"
  elif [ "$b" = roll ] && [ -n "$had" ]; then
    say "installed $now, the version that was here already"
  else
    say "installed $now"
  fi
done
# `roll agent service install`'s unit (crates/roll-cli/src/agent/service.rs, `unit_path`).
case "$os" in
  apple-darwin) unit=${HOME:-}/Library/LaunchAgents/sh.roll.agent.plist ;;
  *) unit=${XDG_CONFIG_HOME:-${HOME:-}/.config}/systemd/user/roll-agent.service ;;
esac

case ":$PATH:" in
  *":$DIR:"*) ;;
  *) say "$DIR isn't on your PATH: add  export PATH=\"$DIR:\$PATH\"  to your shell's profile" ;;
esac
if [ -n "$code" ]; then
  # The code goes to roll in its environment, never on a command line.
  set -- "$DIR/roll"
  [ -z "$api" ] || set -- "$@" --api "$api"
  say "connecting this computer to roll"
  ROLL_AGENT_CODE=$code "$@" agent login \
    || die "couldn't connect this computer: an install code works once, for 15 minutes; copy a fresh command under Connect your computer in the dashboard"
  if "$@" agent service install; then
    say "done: installed roll, connected this computer, and the agent runs in the background (at login, and again if it stops)"
    say "stop it: roll agent service uninstall    remove this computer from roll: roll agent logout"
  else
    say "connected, but the background service couldn't be installed (above): run  roll agent up  in a terminal to keep this computer connected"
    exit 1
  fi
else
  if [ -f "$unit" ]; then
    say "roll agent runs in the background here and keeps the roll it started with. Once its work is done, restart it: roll agent service install"
  elif [ -n "$had" ]; then
    say "if roll agent up is running in a terminal, stop it and start it again: it keeps the roll it started with"
  fi
  if [ "$rolld" = 1 ]; then
    say "next: start rolld as https://github.com/$REPO/blob/main/docs/secrets/getting-started.md (step 0) shows"
  elif [ ! -f "$unit" ]; then
    say "next: roll agent login, then roll agent service install (or roll agent up in a terminal)"
  fi
fi
