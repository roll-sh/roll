#!/bin/sh
# roll's compute entrypoint (docs/postgres/pooled-url.md, "Phase 2b"). For the server it starts
# PgBouncer beside Postgres when ROLL_POOLER=1, in a loop that restarts it after a crash, then
# execs the image's own entrypoint, so Postgres stays the container's main process: its exit ends
# the compute. Any other command (pg_basebackup, sh) runs as the image's entrypoint runs it.
set -eu

case "${1:-}" in
  -* | postgres) ;;
  *) exec docker-entrypoint.sh "$@" ;;
esac
if [ "${1:-}" = postgres ]; then shift; fi

# pg-control runs the compute as the host user that owns its data (`--user uid:gid`), which has
# no name here. `peer` needs one: the user is `postgres` (pg_ident.conf maps it to the pooler's
# auth_query role), through the image's nss_wrapper. Named by its `.so.0`, so the image's
# entrypoint, which clears its own `libnss_wrapper.so` after initdb, leaves this one.
if ! getent passwd "$(id -u)" >/dev/null 2>&1; then
  nss=$(mktemp -d)
  printf 'postgres:x:%s:%s:PostgreSQL:/var/lib/postgresql:/sbin/nologin\n' "$(id -u)" "$(id -g)" > "$nss/passwd"
  printf 'postgres:x:%s:\n' "$(id -g)" > "$nss/group"
  export LD_PRELOAD=/usr/lib/libnss_wrapper.so.0 NSS_WRAPPER_PASSWD="$nss/passwd" NSS_WRAPPER_GROUP="$nss/group"
fi

# The data directory's own HBA file is the image's too, so a start without `-c hba_file` (another
# entrypoint, a manual `postgres -D`) trusts nothing either. A new cluster's initdb writes none:
# its file asks for SCRAM, and the next start replaces it.
if [ -n "${PGDATA:-}" ] && [ -f "$PGDATA/PG_VERSION" ]; then
  cp /etc/roll/pg_hba.conf "$PGDATA/pg_hba.conf"
  cp /etc/roll/pg_ident.conf "$PGDATA/pg_ident.conf"
fi
export POSTGRES_INITDB_ARGS="--auth-local=scram-sha-256 --auth-host=scram-sha-256 ${POSTGRES_INITDB_ARGS:-}"

if [ "${ROLL_POOLER:-0}" = 1 ]; then
  # The per-compute settings, from the compute's size (pg-control's `Config::pool_settings`).
  for v in ROLL_POOL_SIZE ROLL_POOL_MAX_DB ROLL_POOL_MAX_PREPARED; do
    eval "n=\${$v:-}"
    case "$n" in
      '' | *[!0-9]*) echo "roll-start.sh: $v must be a whole number" >&2; exit 64 ;;
    esac
  done
  # One place, so a resize (roll-pool-size.sh) changes what a restart below reads too.
  mkdir -p -m 700 /tmp/roll-pooler
  conf=/tmp/roll-pooler/pgbouncer.ini
  sed -e "s/^default_pool_size = .*/default_pool_size = $ROLL_POOL_SIZE/" \
      -e "s/^max_db_connections = .*/max_db_connections = $ROLL_POOL_MAX_DB/" \
      -e "s/^max_prepared_statements = .*/max_prepared_statements = $ROLL_POOL_MAX_PREPARED/" \
      /etc/roll/pgbouncer.ini > "$conf"
  # PgBouncer refuses to run as root: as the image's postgres then, as the entrypoint runs Postgres.
  run="pgbouncer $conf"
  if [ "$(id -u)" = 0 ]; then
    chown -R postgres "$(dirname "$conf")"
    run="gosu postgres $run"
  fi
  # Restarted after a crash; an exit of 0 (the admin console's SHUTDOWN, by hand) is final. The
  # loop always exits 0: Postgres, its parent once this script is exec'd, reads another status as
  # a crashed backend.
  (
    until $run; do sleep 1; done
    exit 0
  ) &
fi

exec docker-entrypoint.sh postgres -c hba_file=/etc/roll/pg_hba.conf -c ident_file=/etc/roll/pg_ident.conf "$@"
