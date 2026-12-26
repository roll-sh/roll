#!/bin/bash
# The way out: `source.sql` in our server, dumped by other people's tools, loaded into the real MySQL 8.4, and then the same questions
# to both (`answers` of tests/dumps.rs). Prints what differs.
#   out.sh <our mysql url's port> <the real one's port> <directory of the tools' binaries> [<tool>…]
# Ours is root with the password `secret`, the real one root without; the tools' directories are c57, c80, cmaria and cmydumper, each with
# its libraries, and the 8.4 client's own programs are in $MYSQL_BIN.
set -uo pipefail
OURS=$1; REAL=$2; TOOLS=$3; shift 3; HERE=$(cd "$(dirname "$0")" && pwd); T=$(mktemp -d)
A="-h127.0.0.1 -P$OURS -uroot -psecret"; B="-h127.0.0.1 -P$REAL -uroot"; ALL="--routines --events --triggers"
old() { local d=$TOOLS/$1 p=$2; shift 2; "$d"/ld-linux-x86-64.so.2 --library-path "$d" "$d/$p" "$@"; }
new() { "$MYSQL_BIN/$1" "${@:2}"; }
answers() { (cd "$HERE/../.."; ROLL_DUMPS=answers ROLL_DUMPS_URL=$1 ROLL_DUMPS_TO=$2 cargo test -q --test dumps answers > "$T/answers.log" 2>&1) || tail -5 "$T/answers.log"; }
fill() { new mysql $A -e 'DROP DATABASE IF EXISTS shop' 2> /dev/null; new mysql $A --default-character-set=utf8mb4 < "$HERE/source.sql" 2>&1 | grep -v "Using a password"; }
for tool in ${@:-mysqldump-8.4 mysqldump-8.4-tab mysqldump-8.0 mysqldump-5.7 mariadb-dump mydumper}; do
  rm -f "$T"/*.txt; fill; new mysql $B -e 'DROP DATABASE IF EXISTS shop'; F=$T/$tool.sql
  case $tool in
    mysqldump-8.4) new mysqldump $A $ALL --databases shop > "$F" ;;
    mysqldump-8.4-tab) new mysqldump $A $ALL --single-transaction --quick --hex-blob --order-by-primary --tz-utc --set-gtid-purged=AUTO --source-data=0 --no-tablespaces --add-drop-database --databases shop > "$F" ;;
    mysqldump-8.0) old c80 mysqldump $A $ALL --single-transaction --databases shop > "$F" ;;
    mysqldump-5.7) old c57 mysqldump $A $ALL --default-character-set=utf8mb4 --databases shop > "$F" ;;
    mariadb-dump) old cmaria mariadb-dump --skip-ssl --plugin-dir="$TOOLS/cmaria" $A $ALL --databases shop > "$F" ;;
    mydumper) old cmydumper mydumper -h 127.0.0.1 -P "$OURS" -u root -p secret -B shop -G -E -R -o "$T/mydumper" ;;
  esac 2>&1 | grep -v "Using a password"
  case $tool in
    mydumper) old cmydumper myloader -h 127.0.0.1 -P "$REAL" -u root -o -d "$T/mydumper" 2>&1 | tail -20 ;;
    mariadb-dump) ;;
    *) echo "== $tool: $(wc -c < "$F") bytes"; new mysql $B --default-character-set=utf8mb4 -f < "$F" 2>&1 | head -20 ;;
  esac
  # What MariaDB's tool writes of a MySQL server doesn't load into one (it gives generated columns values): then it is to
  # write the same of ours as of the real one.
  if [ $tool = mariadb-dump ]; then
    new mysql $B -e 'DROP DATABASE IF EXISTS shop'; new mysql $B --default-character-set=utf8mb4 < "$HERE/source.sql"; old cmaria mariadb-dump --skip-ssl --plugin-dir="$TOOLS/cmaria" $B $ALL --databases shop > "$T/real.sql"
    new mysql $B -e 'DROP DATABASE shop'; same() { sed 's/ CHARACTER SET utf8mb4 COLLATE/ COLLATE/g; s/ENGINE=MyISAM/ENGINE=InnoDB/; s/`root`@`localhost`/`root`@`%`/; /^-- Dump completed/d' "$1"; }
    if diff <(same "$F") <(same "$T/real.sql") > "$T/diff.txt"; then echo "== $tool: writes the same"; else echo "== $tool: WRITES OTHER THINGS (<ours, >of the real one)"; cut -c1-300 "$T/diff.txt" | head -40; fi; continue
  fi
  answers "mysql://root:secret@127.0.0.1:$OURS" "$T/ours.txt"; answers "mysql://root@127.0.0.1:$REAL" "$T/real.txt"
  # A table's own collation is said of a column with its character set once it came out of a dump: MySQL's do that too.
  sed -i 's/ CHARACTER SET utf8mb4 COLLATE/ COLLATE/g' "$T/ours.txt" "$T/real.txt"
  # mydumper writes its own sql_mode and time zone before every program, not the program's.
  [ $tool = mydumper ] && sed -i -E 's/ [A-Z_,]*NO_ENGINE_SUBSTITUTION \|( (SYSTEM|\+00:00) \|)?/ its own |/' "$T/ours.txt" "$T/real.txt"
  if diff "$T/ours.txt" "$T/real.txt" > "$T/diff.txt"; then echo "== $tool: the same"; else echo "== $tool: DIFFERENT (<ours, >what the real one has)"; cut -c1-400 "$T/diff.txt" | head -40; fi
done
echo "$T"
