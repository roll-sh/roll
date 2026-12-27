#!/usr/bin/env bash
# The MCP sweep: build rolld, start it with every product on, all its listeners on free loopback
# ports and a throwaway home, and call every MCP tool through /v1/mcp as an agent would
# (scripts/mcp-sweep.py: reads, then writes). It finds what the unit tests can't: a tool whose
# path, query or body the product's own handler rejects, an id the product routes on differently,
# a 5xx. Run it after adding or changing MCP tools, or a product's routes or owner routing.
#
# Only runs when something it covers changed since the last green run. `--force` runs regardless;
# `--reads` skips the write tools. Needs nothing outside this machine. Postgres computes run in
# Docker when it's there (removed on exit: the containers that mount the throwaway home); without it
# their tools answer refusals the sweep counts as fine. An answer that no longer fits the output
# schema its tool publishes fails it; `--record` widens those schemas with what this run saw
# (crates/roll-mcp/src/output-schemas.json, scripts/mcp_output_schemas.py).
set -euo pipefail
cd "$(dirname "$0")/.."

PATHS=(crates Cargo.toml Cargo.lock scripts/test-mcp-sweep.sh scripts/mcp-sweep.py scripts/mcp_output_schemas.py)
STAMP=target/.test-mcp-sweep.hash

force=0 writes=--writes verbose= record=() report=()
for a in "$@"; do
  case "$a" in
    --force) force=1 ;;
    --reads) writes= ;;
    --verbose) verbose=-v ;;
    --record) force=1 record=(--record target/mcp-sweep-samples.json) ;;
    --report) force=1 report=(--report target/mcp-sweep-report.json) ;;
    *) echo "unknown argument $a (--force, --reads, --verbose, --record, --report)" >&2; exit 2 ;;
  esac
done

hash=$(find "${PATHS[@]}" -type f -not -path '*/target/*' 2>/dev/null | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
if [[ $force == 0 && -f $STAMP && "$(cat "$STAMP")" == "$hash" ]]; then
  echo "mcp sweep: no changes since the last green run; skipping (--force to run anyway)"
  exit 0
fi

cargo build -q -p rolld
bin=${CARGO_TARGET_DIR:-target}/debug/rolld

# Every listener on port 0 (the OS picks each as rolld binds it; #596's --addr-file says which). Only
# apps' per-environment ports are a range rolld can't pick: 21 free on loopback now.
read -r -a ports < <(python3 -I - <<'EOF'
import random, socket
def free(p):
    s = socket.socket()
    try:
        s.bind(("127.0.0.1", p)); return True
    except OSError:
        return False
    finally:
        s.close()
for _ in range(200):
    base = random.randrange(20000, 30000)
    if all(free(p) for p in range(base, base + 21)):
        print(" ".join(str(p) for p in range(base, base + 21))); break
EOF
)
[[ ${#ports[@]} == 21 ]] || { echo "mcp sweep: no 21 free loopback ports in a row" >&2; exit 1; }

home=$(mktemp -d)
pid=
# Docker as this user (or through the docker group's shell), for the computes rolld starts.
dock() { if docker info >/dev/null 2>&1; then docker "$@"; else sg docker -c "docker $(printf '%q ' "$@")"; fi; }
cleanup() {
  [[ -n $pid ]] && kill "$pid" 2>/dev/null && wait "$pid" 2>/dev/null || true
  # The Postgres computes this rolld started: exactly the containers that mount its home.
  if command -v docker >/dev/null 2>&1; then
    for n in $(dock ps -a --format '{{.Names}}' 2>/dev/null | grep '^roll-'); do
      dock inspect -f '{{range .Mounts}}{{.Source}} {{end}}' "$n" 2>/dev/null | grep -q "$home/" && dock rm -f -v "$n" >/dev/null 2>&1 || true
    done
    # And its projects' networks (a rolld stopped mid-way leaves them; each holds a subnet).
    for n in $(dock network ls --filter label=roll.home --format '{{.Name}}' 2>/dev/null); do
      h=$(dock network inspect -f '{{index .Labels "roll.home"}}' "$n" 2>/dev/null)
      [[ $h == "$home" || $h == "$home"/* ]] && dock network rm "$n" >/dev/null 2>&1 || true
    done
  fi
  rm -rf "$home"
}
trap cleanup EXIT
umask 077
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$home/token"
export ROLL_ADMIN_TOKEN=$(cat "$home/token") ROLL_SECRET_KEY=$(head -c 32 /dev/urandom | base64)
# Sign-in codes land here: the member pass signs a person in by email code (docs/accounts.md).
export ROLL_ACCOUNTS_OUTBOX="$home/outbox" MCP_SWEEP_OUTBOX="$home/outbox"
# Billing on (docs/billing.md), so its tools read it: no tool reaches Stripe, and without
# ROLL_MACHINES_API_KEY nothing is pushed anywhere.
export ROLL_STRIPE_SECRET_KEY=sk_test_sweep ROLL_STRIPE_WEBHOOK_SECRET=whsec_sweep
L=127.0.0.1
# Every product, those that aren't released too.
export ROLL_PRODUCTS=${ROLL_PRODUCTS:-postgres,redis,streams,tasks,storage,nosql,queues,code,apps,search,packages,sqlite,mysql}
flags=(--home "$home/rolld" --addr-file "$home/addrs.json" --apps-ports "${ports[0]}-${ports[20]}" --apps-ports-host $L)
for name in api proxy redis redis-http sqlite mysql kafka s3 storage-api queues-amqp queues-stomp queues-mqtt queues-stream nosql-cql \
  queues-management queues-web-stomp queues-web-mqtt queues-http nosql-cql-shard-aware nosql-alternator nosql-rest \
  previews-smtp apps-listen search-http; do
  flags+=(--$name $L:0)
done
# As rolld/tests/auth.rs starts it (SMALL_STACK).
RUST_MIN_STACK=${RUST_MIN_STACK:-$((1536 * 1024))} "$bin" "${flags[@]}" > "$home/rolld.log" 2>&1 &
pid=$!
# The API's address once every listener is bound (rolld writes the file then).
for _ in $(seq 120); do
  [[ -s "$home/addrs.json" ]] && break
  kill -0 "$pid" 2>/dev/null || { echo "mcp sweep: rolld exited:" >&2; tail -20 "$home/rolld.log" >&2; exit 1; }
  sleep 1
done
api=http://$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["api"])' "$home/addrs.json") || { echo "mcp sweep: no API address from rolld" >&2; exit 1; }
for _ in $(seq 120); do
  [[ "$(curl -s -m 3 -o /dev/null -w '%{http_code}' "$api/v1/access")" == 401 ]] && break
  kill -0 "$pid" 2>/dev/null || { echo "mcp sweep: rolld exited:" >&2; tail -20 "$home/rolld.log" >&2; exit 1; }
  sleep 1
done

# Whether rolld is still up, and nothing in its log ended one of its threads.
sound() {
  kill -0 "$pid" 2>/dev/null || { echo "mcp sweep: rolld went down" >&2; return 1; }
  ! grep -E 'overflowed its stack|panicked at' "$home/rolld.log" >&2
}

mkdir -p target
if python3 -I scripts/mcp-sweep.py "$api" "$home/token" $writes $verbose ${record[@]+"${record[@]}"} ${report[@]+"${report[@]}"} && sound; then
  if [[ ${#record[@]} -gt 0 ]]; then
    python3 -I scripts/mcp_output_schemas.py target/mcp-sweep-samples.json
  elif [[ ${#report[@]} == 0 ]]; then
    echo "$hash" > "$STAMP"
  fi
else
  mkdir -p target && cp "$home/rolld.log" target/mcp-sweep-rolld.log
  echo "mcp sweep: failures above (rolld's log kept in target/mcp-sweep-rolld.log)" >&2
  exit 1
fi
