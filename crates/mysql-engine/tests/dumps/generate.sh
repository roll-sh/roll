#!/bin/bash
# Makes the dumps here again: `source.sql` loaded into each server and dumped by that server's own tools, all in containers that go
# away after. Needs Docker, and a few minutes for the images. The dumps hold our data alone.
set -euo pipefail
cd "$(dirname "$0")"
N=roll-dumps-$$; docker network create $N > /dev/null; trap 'docker rm -fv $N-db $N-pma > /dev/null 2>&1 || true; docker network rm $N > /dev/null || true' EXIT
start() { # image, then the server's arguments
  docker rm -fv $N-db > /dev/null 2>&1 || true
  docker run -d --name $N-db --network $N --memory 1g --cpus 1 --tmpfs /var/lib/mysql -v "$PWD/source.sql:/source.sql:ro" -e MYSQL_ROOT_PASSWORD=x -e MYSQL_ROOT_HOST=% "$@" > /dev/null
  CLIENT=mysql; DUMP=mysqldump
  case $1 in mariadb*) CLIENT=mariadb; DUMP=mariadb-dump ;; esac
  # The first server that answers over TCP is the one that stays: the image starts another for its own setup.
  for _ in $(seq 90); do docker exec $N-db $CLIENT -h127.0.0.1 -uroot -px -e 'SELECT 1' > /dev/null 2>&1 && break; sleep 2; done
  docker exec $N-db sh -c "$CLIENT -h127.0.0.1 -uroot -px --default-character-set=utf8mb4 < /source.sql"
}
dump() { local to=$1; shift; docker exec $N-db $DUMP -h127.0.0.1 -uroot -px "$@" 2> /dev/null > "$to"; echo "$to $(wc -c < "$to")"; }
ALL="--routines --events --triggers"

start mysql:5.7 --log-bin --server-id=1 --gtid-mode=ON --enforce-gtid-consistency=ON
dump mysqldump-5.7.sql $ALL --databases shop

start mysql:8.0 --gtid-mode=ON --enforce-gtid-consistency=ON --local-infile=ON
dump mysqldump-8.0.sql $ALL --databases shop
dump mysqldump-8.0-one-by-one.sql $ALL --single-transaction --hex-blob --skip-extended-insert --complete-insert --set-gtid-purged=OFF --column-statistics=0 shop
docker run --rm --network $N -v "$PWD:/out" mydumper/mydumper:v0.19.3-3 sh -c "mydumper -h $N-db -u root -p x -B shop -G -E -R --sync-thread-lock-mode=NO_LOCK -o /tmp/d > /dev/null 2>&1; cd /tmp/d; rm -f metadata; for f in *; do echo \"-- file: \$f\"; cat \"\$f\"; done > /out/mydumper.sql; chmod 644 /out/mydumper.sql"
echo "mydumper.sql $(wc -c < mydumper.sql)"
docker run -d --name $N-pma --network $N --memory 512m -e PMA_HOST=$N-db phpmyadmin:5.2 > /dev/null
./phpmyadmin.sh $N-pma > phpmyadmin.sql; echo "phpmyadmin.sql $(wc -c < phpmyadmin.sql)"

start mysql:8.4
dump mysqldump-8.4.sql $ALL --databases shop
dump mysqldump-8.4-compat.sql $ALL --compatible=ansi --no-tablespaces --add-drop-trigger --add-drop-database --order-by-primary --databases shop

start mariadb:11.4
dump mariadb-dump-11.4.sql $ALL --databases shop
