#!/bin/bash
# More of the real MySQL 8.4.13 (in ~/ref/mysql, libraries beside it in lib), so that they share the scripts:
#   real.sh 3308 3309 3310      starts what isn't up on these ports of 127.0.0.1 (root, no password, data in /tmp) and prints ROLL_COMPAT_URL
# As 8.4 by default it has a binary log, which other answers hang on: with one, an UPDATE that changes nothing leaves the
# snapshot's row. But ours takes functions that aren't called DETERMINISTIC, as MySQL does without a log or with
# log_bin_trust_function_creators = 1.
#   REAL_NO_LOG=1 real.sh 3321  one without the log: apps/pma is recorded with it (SHOW BINARY LOGS)
export LD_LIBRARY_PATH=$HOME/ref/mysql/lib; B=$HOME/ref/mysql/bin
one() {
  local D=/tmp/mysql-$1 up="$B/mysqladmin --no-defaults -h127.0.0.1 -P$1 -uroot ping"
  $up >/dev/null 2>&1 && return; mkdir -p "$D"; local O="--no-defaults --basedir=$HOME/ref/mysql --datadir=$D/data --innodb-redo-log-capacity=16M"
  [ -d "$D/data/mysql" ] || $B/mysqld $O --initialize-insecure >"$D/init.log" 2>&1
  setsid nohup $B/mysqld $O --port="$1" --bind-address=127.0.0.1 --socket="$D/s" --mysqlx=OFF --log-bin-trust-function-creators=1 ${REAL_NO_LOG:+--skip-log-bin} --innodb-buffer-pool-size=128M \
    --innodb-flush-log-at-trx-commit=0 --sync-binlog=0 --innodb-use-native-aio=0 >"$D/log" 2>&1 </dev/null &
  for _ in $(seq 100); do $up >/dev/null 2>&1 && return; sleep .3; done; tail "$D/log" >&2; return 1
}
for p in "$@"; do one "$p" & done; wait
printf 'mysql://root@127.0.0.1:%s,' "$@" | sed 's/,$/\n/'
