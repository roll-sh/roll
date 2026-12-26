#!/bin/sh
# A GitHub job's machine (deploy/ci-runner/Dockerfile, `actions`), as root, before its runner: the
# places jobs fill are put on the home disk, and the job may be root here.
set -eu
disk=/home/runner
mkdir -p "$disk"
chown runner:runner "$disk"
# Layers are unpacked without it.
chmod u+s /usr/bin/sudo

# on MODE PLACE...: PLACE is a directory of the disk from now on.
on() {
  mode=$1
  shift
  for place in "$@"; do
    there="$disk/.places$place"
    mkdir -p "$there" "$place"
    chown runner:runner "$there"
    chmod "$mode" "$there"
    mount --bind "$there" "$place"
  done
}
on 1777 /tmp /var/tmp
on 0755 /opt/hostedtoolcache
# apt's: as root's as it was.
on 0755 /var/cache/apt/archives /var/lib/apt/lists
chown root:root /var/cache/apt/archives /var/lib/apt/lists
mkdir -p /var/cache/apt/archives/partial /var/lib/apt/lists/partial

# The job's files where workflows written for GitHub's machines look for them.
mkdir -p "$disk/work" /opt/actions-runner/_work
chown runner:runner "$disk/work" /opt/actions-runner/_work
mount --bind "$disk/work" /opt/actions-runner/_work

exec roll ci runner up
