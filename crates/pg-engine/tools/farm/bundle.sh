#!/bin/sh
# bundle.sh <directory>: PostgreSQL 18.6 with its libraries, out of the image the tools pin, into <directory>/pg. It runs
# without Docker, but only at that path (the loader's is written into each program). For another host:
# bundle.sh <directory here> <the path it will have there>. Needs Docker, and the network for patchelf.
set -eu
here=$(realpath -m "$1") there=${2:-$(realpath -m "$1")}
image=${BUNDLE_IMAGE:-postgres@sha256:77f585114c32fbca283dc835b0596f4e52b51b4c6662d7810b2f4084f60a1873}
mkdir -p "$here"
[ ! -e "$here/pg" ] || { echo "$here/pg is there already"; exit 1; }
docker run --rm -i -v "$here:/out" --entrypoint sh "$image" -s "$there/pg" "$(id -u):$(id -g)" <<'EOF'
set -eu
apk add --no-cache patchelf >/dev/null
at=$1 to=/out/pg
mkdir -p $to/bin $to/lib/postgresql $to/share $to/icu
for b in postgres initdb pg_ctl psql pg_dump pg_dumpall pg_restore pg_isready pg_config createdb dropdb createuser dropuser vacuumdb reindexdb clusterdb pg_amcheck; do cp /usr/local/bin/$b $to/bin/; done
cp /usr/bin/zstd $to/bin/  # (pg_dump's tests call it.)
cp -r /usr/local/share/postgresql $to/share/
cp -r /usr/share/icu/* $to/icu/
for f in /usr/local/lib/postgresql/*.so; do
  case $f in *perl*|*python*|*pltcl*|*llvm*) ;; *) cp $f $to/lib/postgresql/ ;; esac
done
for f in $to/bin/* $to/lib/postgresql/*.so; do ldd $f 2>/dev/null | awk '/=>/ {print $3}'; done | grep '^/' | sort -u |
  while read -r l; do cp -L $l $to/lib/; done
cp -L /lib/ld-musl-x86_64.so.1 $to/lib/
for f in $to/lib/*.so* $to/lib/postgresql/*.so; do
  case $f in *ld-musl*) ;; *) patchelf --set-rpath $at/lib $f ;; esac
done
for f in $to/bin/*; do patchelf --set-interpreter $at/lib/ld-musl-x86_64.so.1 --set-rpath $at/lib $f; done
chown -R $2 $to
EOF
[ "$here" != "$there" ] || "$here/pg/bin/postgres" --version
