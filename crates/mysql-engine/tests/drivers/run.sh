#!/bin/bash
# Real drivers against a server of ours or the real one, each compared with what it printed against MySQL 8.4.13:
#   run.sh HOST PORT [record] [node|python|go|java ...]      as root (ROLL_ROOT_PASSWORD) it makes a database for each.
#   Roll mysql: the example `serve` with the users of ../apps/run.sh users.
# Downloads the drivers (npm, PyPI, Go's proxy, Maven Central) into ~/.cache/roll-mysql-drivers; needs node, python3, go and java (17+).
cd "$(dirname "$0")" || exit 1; HERE=$PWD H=$1 P=$2; shift 2; RECORD=; [ "$1" = record ] && { RECORD=1; shift; }
[ "$RECORD" ] && [ "$ROLL_ROOT_PASSWORD" ] && { echo "what is expected comes from the real MySQL only"; exit 2; }
W=${ROLL_DRIVERS_DIR:-$HOME/.cache/roll-mysql-drivers}; mkdir -p "$W/node" "$W/go" "$W/java" "$W/out"; wrong=0
node_() { cd "$W/node" && { grep -qs '"version": "3.27.0"' node_modules/mysql2/package.json || { npm init -y; npm i --no-fund --no-audit mysql2@3.27.0; } >/dev/null 2>&1; cp "$HERE/node.mjs" . && node node.mjs "$H" "$P" "$D"; }; }
python_() { cd "$W" && { PYTHONHASHSEED=0 py/bin/python "$HERE/python.py" "$H" "$P" "$D"; }; }
go_() { cd "$W/go" && cp "$HERE/main.go" . && { [ -f go.mod ] || { go mod init drivers; go get github.com/go-sql-driver/mysql@v1.9.3; } >/dev/null 2>&1; go run . "$H" "$P" "$D"; }; }
java_() { cd "$W/java" && J=mysql-connector-j-9.5.0.jar && { [ -f $J ] || curl -sSfO https://repo1.maven.org/maven2/com/mysql/mysql-connector-j/9.5.0/$J; } && java -cp $J "$HERE/Jdbc.java" "$H" "$P" "$D"; }
[ -x "$W/py/bin/python" ] || { python3 -m venv "$W/py" && "$W/py/bin/pip" -q install pymysql==1.1.2 cryptography mysql-connector-python==9.5.0; }
names=(${@:-node python go java})
"$W/py/bin/python" - "$H" "$P" "${names[@]}" <<'S' || exit 1
import os, sys, pymysql
c = pymysql.connect(host=sys.argv[1], port=int(sys.argv[2]), user="root", password=os.environ.get("ROLL_ROOT_PASSWORD", ""), charset="utf8mb4", autocommit=True).cursor()
for name in sys.argv[3:]:
    for q in open("setup.sql", encoding="utf8").read().replace("drivers", "drivers_" + name).split(";\n"):
        if q.strip() and not ("USER" in q[:12] or q.startswith("GRANT")) or "ROLL_ROOT_PASSWORD" not in os.environ and q.strip(): c.execute(q)
try: c.execute("SET GLOBAL local_infile = 1")
except pymysql.Error as e: print("local_infile:", e)
S
for d in "${names[@]}"; do (D=drivers_$d; ${d}_ >"$W/out/$d.txt" 2>&1 || echo "ended with $?" >>"$W/out/$d.txt") & done; wait
for d in "${names[@]}"; do
  if [ "$RECORD" ] && tail -1 "$W/out/$d.txt" | grep -q "^ended with"; then echo "$d: not recorded, it crashed"; tail -6 "$W/out/$d.txt"; wrong=1
  elif [ "$RECORD" ]; then cp "$W/out/$d.txt" "$HERE/expected/$d.txt"; echo "$d: $(wc -l <"$W/out/$d.txt") lines recorded"
  elif diff "$HERE/expected/$d.txt" "$W/out/$d.txt" >"$W/out/$d.diff"; then echo "$d: the same"
  else echo "$d: $(grep -c '^[<>]' "$W/out/$d.diff") lines differ ($W/out/$d.diff)"; head -${ROLL_DRIVERS_LINES:-20} "$W/out/$d.diff"; wrong=1; fi
done; exit $wrong
