#!/bin/bash
# Captures what Elasticsearch 9.5.5 sends and records for Watcher's slack, pagerduty and email
# actions, against fake receivers that answer as roll's test fakes do (notify/testing.rs), into
# capture.json beside this script. `xpack::watcher::notify::tests` compares roll with it.
#
# Needs Docker (`sg docker -c` on the shared server), python3 and openssl. Everything listens on
# 127.0.0.1 only (the container shares the host's network so it reaches the fakes). PagerDuty's
# endpoint is fixed (https://events.pagerduty.com/v2/enqueue): the watches name a `proxy`, which
# the fake terminates with a throwaway CA the container trusts (`xpack.http.ssl.certificate_authorities`).
# Usage: capture.sh [ES port, default 39201]
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
port=${1:-39201}
name=roll-watcher-notify-capture-$$
work=$(mktemp -d)
http=39280 proxy=39281 smtp=39225
docker_() { if docker info >/dev/null 2>&1; then docker "$@"; else sg docker -c "docker $(printf '%q ' "$@")"; fi; }
cleanup() { docker_ rm -fv "$name" >/dev/null 2>&1 || true; [ -n "${fakes:-}" ] && kill "$fakes" 2>/dev/null || true; rm -rf "$work"; }
trap cleanup EXIT

cd "$work"
openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -days 2 -subj "/CN=capture-ca" -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=keyCertSign" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -keyout pd.key -out pd.csr -subj "/CN=events.pagerduty.com" 2>/dev/null
printf "subjectAltName=DNS:events.pagerduty.com\n" > ext
openssl x509 -req -in pd.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out pd.pem -days 2 -extfile ext 2>/dev/null
chmod 644 ca.pem
python3 -I "$here/fakes.py" "$work/log.jsonl" $http $proxy $smtp pd.pem pd.key & fakes=$!

keystore="bin/elasticsearch-keystore create >/dev/null 2>&1
printf %s http://127.0.0.1:$http/services/T000/B000/slack-token-1 | bin/elasticsearch-keystore add -x xpack.notification.slack.account.ops.secure_url
printf %s routing-key-2 | bin/elasticsearch-keystore add -x xpack.notification.pagerduty.account.pd.secure_service_api_key
printf %s smtp-pw-3 | bin/elasticsearch-keystore add -x xpack.notification.email.account.mail.smtp.secure_password
exec /usr/local/bin/docker-entrypoint.sh eswrapper"
docker_ run -d --name "$name" --network host -v "$work/ca.pem:/usr/share/elasticsearch/config/capture-ca.pem:ro" \
  -e discovery.type=single-node -e xpack.security.enabled=false -e http.port=$port -e transport.port=$((port + 100)) \
  -e network.host=127.0.0.1 -e xpack.http.ssl.certificate_authorities=/usr/share/elasticsearch/config/capture-ca.pem \
  -e ES_JAVA_OPTS='-Xms1g -Xmx1g' -e xpack.ml.enabled=false --entrypoint bash \
  docker.elastic.co/elasticsearch/elasticsearch:9.5.5 -c "$keystore" >/dev/null
es=http://127.0.0.1:$port
for _ in $(seq 1 60); do curl -sf -m 2 $es/_cluster/health >/dev/null && break; sleep 3; done
j() { curl -sf -H 'content-type: application/json' "$@"; }
j -XPOST "$es/_license/start_trial?acknowledge=true" >/dev/null
j -XPUT $es/_cluster/settings -d '{"persistent":{
  "xpack.notification.slack.account.ops.message_defaults.from":"roll-watcher",
  "xpack.notification.pagerduty.account.pd.event_defaults.client":"defclient",
  "xpack.notification.email.account.mail.smtp.host":"127.0.0.1","xpack.notification.email.account.mail.smtp.port":'$smtp',
  "xpack.notification.email.account.mail.smtp.auth":true,"xpack.notification.email.account.mail.smtp.user":"alice",
  "xpack.notification.email.account.mail.email_defaults.from":"watcher@example.com"}}' >/dev/null

proxy_json="{\"host\":\"127.0.0.1\",\"port\":$proxy}"
python3 -I - "$here/watches.json" "$proxy_json" > watches.json <<'PY'
import json, sys
w = json.load(open(sys.argv[1]))
for watch in w.values():
    for a in watch["actions"].values():
        if "pagerduty" in a:
            a["pagerduty"]["proxy"] = json.loads(sys.argv[2])
print(json.dumps(w))
PY
out='{}'
for id in $(python3 -I -c 'import json,sys; print(" ".join(json.load(open(sys.argv[1]))))' watches.json); do
  : > log.jsonl
  python3 -I -c 'import json,sys; print(json.dumps(json.load(open(sys.argv[1]))[sys.argv[2]]))' watches.json "$id" > w.json
  j -XPUT "$es/_watcher/watch/$id?active=false" -d @w.json >/dev/null
  j -XPOST "$es/_watcher/watch/$id/_execute" -d '{}' > ran.json
  sleep 1
  out=$(python3 -I - "$id" "$out" <<'PY'
import json, sys
out = json.loads(sys.argv[2])
actions = json.load(open("ran.json"))["watch_record"]["result"]["actions"]
received = [json.loads(l) for l in open("log.jsonl")]
out[sys.argv[1]] = {"actions": sorted(actions, key=lambda a: a["id"]), "received": sorted(received, key=json.dumps)}
print(json.dumps(out))
PY
)
done
echo "$out" | python3 -I -c 'import json,sys; print(json.dumps(json.load(sys.stdin), indent=1, sort_keys=False))' > "$here/capture.json"
echo "wrote $here/capture.json"
