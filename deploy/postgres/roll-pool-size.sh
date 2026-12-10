#!/bin/sh
# roll-pool-size.sh <default_pool_size> <max_db_connections>: a running compute's pooler at a new
# size (pg-control's resize): written to the config roll-start.sh made, which a restart reads,
# then RELOADed on the admin console. Clients and servers stay.
set -eu
for n in "$1" "$2"; do
  case "$n" in
    '' | *[!0-9]*) echo "roll-pool-size.sh: sizes are whole numbers" >&2; exit 64 ;;
  esac
done
conf=/tmp/roll-pooler/pgbouncer.ini
sed -i -e "s/^default_pool_size = .*/default_pool_size = $1/" -e "s/^max_db_connections = .*/max_db_connections = $2/" "$conf"
exec psql -h /tmp -p 6432 -U postgres -d pgbouncer -qAX -c RELOAD
