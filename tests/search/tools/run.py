#!/usr/bin/env python3
"""The tools matrix: the dashboards and log shippers teams already run, unmodified and pinned,
each in its own container against roll search (docs/search/compatibility.md, "Tools").

    tests/search/tools/run.sh [tool…]     (default: all; names as in TOOLS below)

It builds search-dev (SEARCH_DEV=<binary> skips that) and starts two in-memory instances on
127.0.0.1: the elasticsearch dialect on $ROLL_PORT (default 19760) and the opensearch dialect on
$ROLL_PORT+1. Both have users, as a team sets them up on a roll cluster: the elasticsearch one
native users `kibana-server` (role `kibana_system`) and `tools` (a superuser), the opensearch
one internal users `kibanaserver`, `tools` (all_access) and `tools-other` (`kibana_user` and the
global tenant), and the Dashboards tenant `tools-team`. Containers use --network host; the dashboards
listen on 127.0.0.1 ($ROLL_PORT+2 and up). Each step is bounded, its container named
roll-tools-<ROLL_TOOLS_ID or pid>-<tool>, memory-limited and removed by that name afterwards.

Prints one line per check and a table per tool; exits non-zero when a check fails. Container
logs are in target/search-tools/<tool>.log.
"""

import base64
import calendar
import json
import os
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "../../.."))
OUT = os.path.join(ROOT, "target/search-tools")
ID = os.environ.get("ROLL_TOOLS_ID") or str(os.getpid())
PORT = int(os.environ.get("ROLL_PORT", "19760"))
ES, OS = f"http://127.0.0.1:{PORT}", f"http://127.0.0.1:{PORT + 1}"
KIBANA_PORT, OSD_PORT, GRAFANA_PORT = PORT + 2, PORT + 3, PORT + 4
PASSWORD = "Kq9-matrix-Pw!"

IMAGES = {
    "kibana": "docker.elastic.co/kibana/kibana:9.5.5",
    "osd": "opensearchproject/opensearch-dashboards:3.9.0",
    "grafana": "grafana/grafana:13.3.2",
    "filebeat": "docker.elastic.co/beats/filebeat:9.5.5",
    "fluent-bit": "fluent/fluent-bit:5.2.1",
    "vector": "timberio/vector:0.63.0-debian",
    "logstash": "docker.elastic.co/logstash/logstash:9.5.5",
}

# The fixed log every shipper sends: 20 lines, 5 of them for /checkout.
LINES = os.path.join(HERE, "app.lines")


# ---------------------------------------------------------------------------------- helpers

def docker(*args, check=True, capture=False):
    cmd = ["docker", *args]
    if os.environ.get("ROLL_TOOLS_SG"):
        cmd = ["sg", "docker", "-c", shlex.join(cmd)]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"docker {args[0]} failed: {r.stderr.strip()[:500]}")
    return r.stdout if capture else r.returncode


def http(method, url, body=None, auth=None, headers=None, raw=None, timeout=60):
    """(status, parsed JSON or text). `auth` is (user, password)."""
    h = dict(headers or {})
    data = None
    if raw is not None:
        data = raw.encode()
        h.setdefault("Content-Type", "application/x-ndjson")
    elif body is not None:
        data = json.dumps(body).encode()
        h.setdefault("Content-Type", "application/json")
    if auth:
        h["Authorization"] = "Basic " + base64.b64encode(f"{auth[0]}:{auth[1]}".encode()).decode()
    req = urllib.request.Request(url, data=data, method=method, headers=h)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            status, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    except (urllib.error.URLError, ConnectionError, TimeoutError, OSError) as e:
        return 0, str(e)
    try:
        return status, json.loads(text)
    except ValueError:
        return status, text


def wait_for(what, fn, timeout):
    """Polls `fn` until it returns a true value; raises after `timeout` seconds."""
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            last = fn()
            if last:
                return last
        except Exception as e:  # noqa: BLE001 (a poll that failed is a poll that didn't pass)
            last = e
        time.sleep(3)
    raise TimeoutError(f"{what}: not after {timeout}s (last: {str(last)[:300]})")


class Step:
    """One tool: its container(s), its checks and their results."""

    def __init__(self, tool):
        self.tool = tool
        self.image = IMAGES[tool]
        self.checks = []
        self.containers = []

    def run(self, name, args, memory):
        cname = f"roll-tools-{ID}-{name}"
        docker("rm", "-f", cname, check=False)
        docker("run", "-d", "--name", cname, "--network", "host", "-m", memory, *args)
        self.containers.append(cname)
        return cname

    def check(self, what, fn):
        start = time.time()
        try:
            detail = fn()
            ok = True
        except Exception as e:  # noqa: BLE001
            detail, ok = f"{type(e).__name__}: {e}", False
        self.checks.append((what, ok, str(detail or "")[:200], time.time() - start))
        print(f"  {'ok  ' if ok else 'FAIL'} {self.tool:<10} {what}: {str(detail or '')[:160]}", flush=True)
        return ok

    def cleanup(self):
        os.makedirs(OUT, exist_ok=True)
        with open(os.path.join(OUT, f"{self.tool}.log"), "w") as f:
            for c in self.containers:
                r = subprocess.run(["sg", "docker", "-c", f"docker logs {c}"] if os.environ.get("ROLL_TOOLS_SG") else ["docker", "logs", c], capture_output=True, text=True)
                f.write(f"==== {c}\n{r.stdout}{r.stderr}\n")
        for c in self.containers:
            docker("rm", "-f", c, check=False)


def expect(cond, detail):
    if not cond:
        raise AssertionError(detail)
    return detail


ROLL_ES = ("tools", PASSWORD)
# The opensearch dialect's Dashboards tenant, and a user it isn't granted to.
TENANT = "tools-team"
OTHER = ("tools-other", PASSWORD)
SEARCH_RANGE = {"range": {"@timestamp": {"gte": "2026-11-21T00:00:00Z", "lte": "2026-11-22T00:00:00Z"}}}
# Discover's query, and a visualization's date_histogram, as the dashboards send them.
DISCOVER = {"size": 5, "sort": [{"@timestamp": "desc"}], "query": SEARCH_RANGE,
            "aggs": {"h": {"date_histogram": {"field": "@timestamp", "fixed_interval": "10m", "min_doc_count": 0}}}}


def seed(url):
    """`tools-web`: 20 requests on 2026-11-21 between 10:00 and 10:57, 4 paths."""
    mappings = {"properties": {"@timestamp": {"type": "date"}, "method": {"type": "keyword"}, "path": {"type": "keyword"},
                               "status": {"type": "integer"}, "took_ms": {"type": "long"}, "message": {"type": "text"}}}
    http("PUT", f"{url}/tools-web", {"mappings": mappings}, ROLL_ES)
    lines = []
    for i in range(20):
        lines.append(json.dumps({"index": {}}))
        lines.append(json.dumps({"@timestamp": f"2026-11-21T10:{i * 3:02d}:00Z", "method": ["GET", "POST"][i % 2], "path": f"/p{i % 4}",
                                 "status": [200, 404, 500, 200][i % 4], "took_ms": 10 + i, "message": f"line {i}"}))
    st, r = http("POST", f"{url}/tools-web/_bulk?refresh=true", raw="\n".join(lines) + "\n", auth=ROLL_ES)
    expect(st == 200 and not r.get("errors"), f"seeding tools-web: {st} {str(r)[:200]}")


def discover_ok(r):
    raw = r.get("rawResponse") or {}
    buckets = [b["doc_count"] for b in raw.get("aggregations", {}).get("h", {}).get("buckets", [])]
    total = raw.get("hits", {}).get("total")
    total = total.get("value") if isinstance(total, dict) else total
    return expect(total == 20 and len(raw["hits"]["hits"]) == 5 and buckets == [4, 3, 3, 4, 3, 3], f"total {total}, buckets {buckets}")


# ---------------------------------------------------------------------------------- dashboards

def kibana(s):
    url = f"http://127.0.0.1:{KIBANA_PORT}"
    s.run("kibana", ["-e", "SERVER_HOST=127.0.0.1", "-e", f"SERVER_PORT={KIBANA_PORT}", "-e", f"ELASTICSEARCH_HOSTS={ES}",
                     "-e", "ELASTICSEARCH_USERNAME=kibana-server", "-e", f"ELASTICSEARCH_PASSWORD={PASSWORD}",
                     "-e", "XPACK_ENCRYPTEDSAVEDOBJECTS_ENCRYPTIONKEY=roll-tools-matrix-not-a-secret-0001",
                     "-e", "TELEMETRY_OPTIN=false", "-e", "NEWSFEED_ENABLED=false", s.image], "3g")
    internal = {"kbn-xsrf": "x", "elastic-api-version": "1", "x-elastic-internal-origin": "kibana"}

    def available():
        st, r = http("GET", f"{url}/api/status", auth=ROLL_ES)
        return st == 200 and r["status"]["overall"]["level"] == "available" and r["status"]["overall"]["level"]

    s.check("starts as a kibana_system user; status available", lambda: wait_for("kibana", available, 420))

    def system_indices():
        need = [".kibana", ".kibana_analytics", ".kibana_task_manager", ".kibana_alerting_cases", ".kibana_security_solution"]
        missing = [a for a in need if http("HEAD", f"{ES}/{a}", auth=ROLL_ES)[0] != 200]
        return expect(not missing, f"missing {missing}" if missing else f"{', '.join(need)} migrated")

    s.check("saved-object and task manager indices set up", system_indices)

    def views():
        st, r = http("GET", f"{ES}/_query/view/$.alert-actions", auth=ROLL_ES)
        return expect(st == 200, f"alerting's ES|QL views made as Kibana's user: {st}")

    s.check("alerting's own ES|QL views", lambda: wait_for("views", views, 120))

    def login():
        st, r = http("POST", f"{url}/internal/security/login", {"providerType": "basic", "providerName": "basic", "currentURL": f"{url}/login",
                                                                   "params": {"username": "tools", "password": PASSWORD}},
                     headers={"kbn-xsrf": "x", "x-elastic-internal-origin": "kibana"})
        expect(st == 200, f"login: {st} {str(r)[:200]}")
        st, me = http("GET", f"{url}/internal/security/me", auth=ROLL_ES, headers=internal)
        return expect(st == 200 and me.get("username") == "tools", f"logged in as {me.get('username')} ({', '.join(me.get('roles', []))})")

    s.check("a user logs in (basic, _security/_authenticate)", login)

    def data_view():
        st, r = http("POST", f"{url}/api/data_views/data_view", {"data_view": {"id": "tools-web", "title": "tools-web", "timeFieldName": "@timestamp"}},
                     auth=ROLL_ES, headers={"kbn-xsrf": "x"})
        expect(st == 200, f"data view: {st} {str(r)[:200]}")
        st, f = http("GET", f"{url}/internal/data_views/fields?pattern=tools-web&apiVersion=1", auth=ROLL_ES, headers=internal)
        names = sorted(x["name"] for x in f.get("fields", [])) if st == 200 else f
        return expect("took_ms" in names and "@timestamp" in names, f"saved; fields {names}")

    s.check("a data view is saved and lists its fields", data_view)

    def discover():
        st, r = http("POST", f"{url}/internal/search/ese", {"params": {"index": "tools-web", "body": DISCOVER}}, auth=ROLL_ES, headers=internal)
        expect(st == 200, f"{st} {str(r)[:200]}")
        return discover_ok(r)

    s.check("Discover's search with a date_histogram (async search)", discover)

    def esql():
        q = "FROM tools-web | STATS c = COUNT(*) BY path | SORT path"
        st, r = http("POST", f"{url}/internal/search/esql_async", {"params": {"query": q}}, auth=ROLL_ES, headers=internal)
        vals = (r.get("rawResponse") or {}).get("values") if st == 200 else r
        return expect(vals == [[5, "/p0"], [5, "/p1"], [5, "/p2"], [5, "/p3"]], f"ES|QL in Discover: {vals}")

    s.check("ES|QL in Discover", esql)

    def restart():
        docker("restart", s.containers[0])
        wait_for("kibana after a restart", available, 420)
        st, r = http("GET", f"{url}/api/data_views/data_view/tools-web", auth=ROLL_ES, headers={"kbn-xsrf": "x"})
        return expect(st == 200, f"the data view after a restart: {st}")

    s.check("restarts on its own indices; the data view is kept", restart)


def java_hash(s):
    h = 0
    for i in range(0, len(s.encode("utf-16-be")), 2):
        h = (31 * h + int.from_bytes(s.encode("utf-16-be")[i:i + 2], "big")) & 0xFFFFFFFF
    return h - (1 << 32) if h >= 1 << 31 else h


def tenant_index(tenant):
    """The Security plugin's index of a Dashboards tenant."""
    return f".kibana_{java_hash(tenant)}_" + "".join(c for c in tenant.lower() if c.isascii() and c.isalnum())


def osd(s):
    url = f"http://127.0.0.1:{OSD_PORT}"
    s.run("osd", ["-e", "SERVER_HOST=127.0.0.1", "-e", f"SERVER_PORT={OSD_PORT}", "-e", f"OPENSEARCH_HOSTS={OS}",
                  "-e", "OPENSEARCH_USERNAME=kibanaserver", "-e", f"OPENSEARCH_PASSWORD={PASSWORD}", s.image], "3g")
    # Dashboards' tenant of a request: `global`, `private` or a tenant's name (multitenancy is
    # on: without one, a request is the user's private tenant's).
    xsrf = {"osd-xsrf": "true", "securitytenant": "global"}

    def green():
        st, r = http("GET", f"{url}/api/status", auth=ROLL_ES)
        return st == 200 and r["status"]["overall"]["state"] == "green" and "green"

    s.check("starts as kibanaserver with its security plugin; status green", lambda: wait_for("osd", green, 420))

    def login():
        st, r = http("POST", f"{url}/auth/login", {"username": "tools", "password": PASSWORD}, headers=xsrf)
        return expect(st == 200 and r.get("username") == "tools", f"login: {st} roles {r.get('roles') if isinstance(r, dict) else r}")

    s.check("a user logs in (authinfo, dashboardsinfo)", login)

    def pattern():
        st, r = http("POST", f"{url}/api/saved_objects/index-pattern/tools-web", {"attributes": {"title": "tools-web", "timeFieldName": "@timestamp"}},
                     auth=ROLL_ES, headers=xsrf)
        expect(st == 200, f"index pattern: {st} {str(r)[:200]}")
        st, f = http("GET", f"{url}/api/index_patterns/_fields_for_wildcard?pattern=tools-web", auth=ROLL_ES, headers=xsrf)
        names = sorted(x["name"] for x in f.get("fields", [])) if st == 200 else f
        st, doc = http("GET", f"{OS}/.kibana/_doc/index-pattern:tools-web", auth=ROLL_ES)
        return expect("took_ms" in names and st == 200 and doc.get("found"), f"saved in {doc.get('_index') if st == 200 else doc}; fields {names}")

    s.check("an index pattern is saved (.kibana) and lists its fields", pattern)

    team = {"osd-xsrf": "true", "securitytenant": TENANT}
    obj = f"{url}/api/saved_objects/index-pattern/tools-tenant"

    def tenants():
        st, r = http("POST", obj, {"attributes": {"title": "tools-*", "timeFieldName": "@timestamp"}}, auth=ROLL_ES, headers=team)
        expect(st == 200, f"saved in {TENANT}: {st} {str(r)[:200]}")
        st, _ = http("GET", obj, auth=ROLL_ES, headers=team)
        expect(st == 200, f"read back in {TENANT}: {st}")
        seen = {t: http("GET", obj, auth=ROLL_ES, headers={"osd-xsrf": "true", "securitytenant": t})[0] for t in ("global", "private")}
        other = http("GET", obj, auth=OTHER, headers=team)[0]
        expect(set(seen.values()) == {404} and other != 200, f"from the global and private tenants {seen}, as a user without the tenant {other}")
        index = tenant_index(TENANT)
        st, doc = http("GET", f"{OS}/{index}/_doc/index-pattern:tools-tenant", auth=ROLL_ES)
        expect(st == 200 and doc.get("found"), f"{index}: {st} {str(doc)[:200]}")
        return f"in {doc['_index']}; 404 from global and private, {other} for a user without {TENANT}"

    s.check("a saved object in a custom tenant is invisible from other tenants and users", tenants)

    def discover():
        st, r = http("POST", f"{url}/internal/search/opensearch-with-long-numerals", {"params": {"index": "tools-web", "body": DISCOVER}},
                     auth=ROLL_ES, headers=xsrf)
        expect(st == 200, f"{st} {str(r)[:200]}")
        return discover_ok(r)

    s.check("Discover's search with a date_histogram", discover)

    def restart():
        docker("restart", s.containers[0])
        wait_for("osd after a restart", green, 420)
        st, r = http("GET", f"{url}/api/saved_objects/index-pattern/tools-web", auth=ROLL_ES, headers=xsrf)
        st2, _ = http("GET", obj, auth=ROLL_ES, headers=team)
        return expect(st == 200 and st2 == 200, f"the index pattern after a restart: {st}; the tenant's object: {st2}")

    s.check("restarts on its own indices; the index pattern and the tenant's object are kept", restart)


def grafana(s):
    url = f"http://127.0.0.1:{GRAFANA_PORT}"
    admin = ("admin", "roll-tools-admin-1")
    s.run("grafana", ["-e", "GF_SERVER_HTTP_ADDR=127.0.0.1", "-e", f"GF_SERVER_HTTP_PORT={GRAFANA_PORT}", "-e", f"GF_SECURITY_ADMIN_PASSWORD={admin[1]}",
                      "-e", "GF_ANALYTICS_REPORTING_ENABLED=false", "-e", "GF_ANALYTICS_CHECK_FOR_UPDATES=false",
                      "-e", "GF_PLUGINS_PREINSTALL_DISABLED=true", s.image], "1g")
    wait_for("grafana", lambda: http("GET", f"{url}/api/health")[0] == 200, 180)

    def save_and_test():
        ds = {"name": "roll", "uid": "roll", "type": "elasticsearch", "access": "proxy", "url": ES, "basicAuth": True, "basicAuthUser": "tools",
              "secureJsonData": {"basicAuthPassword": PASSWORD}, "jsonData": {"index": "tools-web", "timeField": "@timestamp", "logMessageField": "message"}}
        st, r = http("POST", f"{url}/api/datasources", ds, admin)
        expect(st == 200, f"data source: {st} {str(r)[:200]}")
        st, r = http("GET", f"{url}/api/datasources/uid/roll/health", auth=admin)
        return expect(st == 200 and r.get("status") == "OK", f"{r.get('message') if isinstance(r, dict) else r}")

    s.check('the Elasticsearch data source: "Save & test"', save_and_test)
    day = lambda d: str(calendar.timegm(time.strptime(d, "%Y-%m-%d")) * 1000)  # noqa: E731
    base = {"datasource": {"type": "elasticsearch", "uid": "roll"}, "timeField": "@timestamp", "intervalMs": 60000, "maxDataPoints": 1000}

    def query(q):
        st, r = http("POST", f"{url}/api/ds/query", {"from": day("2026-11-21"), "to": day("2026-11-22"), "queries": [{**base, "refId": "A", **q}]}, admin)
        res = r.get("results", {}).get("A", {}) if st == 200 else {"error": r}
        expect(not res.get("error"), f"{res.get('error')}")
        return res.get("frames", [])

    def histogram():
        frames = query({"query": "", "metrics": [{"id": "1", "type": "count"}, {"id": "3", "type": "avg", "field": "took_ms"}],
                        "bucketAggs": [{"id": "2", "type": "date_histogram", "field": "@timestamp", "settings": {"interval": "10m", "min_doc_count": "0"}}]})
        counts = [v for v in frames[0]["data"]["values"][1] if v]
        return expect(counts == [4, 3, 3, 4, 3, 3] and len(frames) == 2, f"count per 10m {counts}, and avg took_ms")

    s.check("a date_histogram metric query (count, avg)", histogram)

    def logs():
        frames = query({"query": "status:500", "metrics": [{"id": "1", "type": "logs", "settings": {"limit": "50"}}], "bucketAggs": []})
        fields = [f["name"] for f in frames[0]["schema"]["fields"]]
        msgs = frames[0]["data"]["values"][fields.index("message")]
        return expect(sorted(msgs) == sorted(f"line {i}" for i in range(2, 20, 4)), f"logs for status:500: {msgs}")

    s.check("a logs query", logs)

    def terms():
        frames = query({"query": "", "metrics": [{"id": "1", "type": "count"}],
                        "bucketAggs": [{"id": "2", "type": "terms", "field": "path", "settings": {"size": "10", "order": "desc", "orderBy": "_count"}}]})
        vals = frames[0]["data"]["values"]
        return expect(sorted(vals[0]) == ["/p0", "/p1", "/p2", "/p3"] and vals[1] == [5, 5, 5, 5], f"terms {vals}")

    s.check("a terms query (table)", terms)


# ---------------------------------------------------------------------------------- shippers

def config(name, subs):
    """The tool's config from this directory with the node's address and credentials filled in
    (not every tool reads environment variables in its config)."""
    text = open(os.path.join(HERE, name)).read()
    for k, v in subs.items():
        text = text.replace("${" + k + "}", v)
    path = os.path.join(TMP, name)
    with open(path, "w") as f:
        f.write(text)
    os.chmod(path, 0o644)
    return path


SUBS = {"ES_URL": ES, "ES_HOST": "127.0.0.1", "ES_PORT": str(PORT), "ES_USER": "tools", "ES_PASSWORD": PASSWORD}


def arrives(s, target, extra=None, field="message"):
    """The 20 lines arrive at `target` (a data stream, index or pattern), each line in `field`."""
    def count():
        st, r = http("GET", f"{ES}/{target}/_count", auth=ROLL_ES)
        return st == 200 and r["count"] >= 20 and r["count"]

    def check():
        n = wait_for(f"{target} to hold 20 documents", count, 240)
        st, r = http("GET", f"{ES}/{target}/_count?q={field}:checkout", auth=ROLL_ES)
        expect(n == 20 and st == 200 and r["count"] == 5, f"{n} documents, {r.get('count') if st == 200 else r} for /checkout")
        return f"20 documents in {target}" + (f"; {extra()}" if extra else "")

    s.check(f"ships the log into {target}", check)


def filebeat(s):
    cfg = config("filebeat.yml", SUBS)
    s.run("filebeat", ["--user", "root", "-v", f"{cfg}:/usr/share/filebeat/filebeat.yml:ro", "-v", f"{LINES}:/data/app.log:ro", s.image,
                       "-e", "--strict.perms=false"], "1g")

    def setup():
        _, ds = http("GET", f"{ES}/_data_stream/filebeat-9.5.5", auth=ROLL_ES)
        d = ds["data_streams"][0]
        st, _ = http("GET", f"{ES}/_ilm/policy/filebeat", auth=ROLL_ES)
        expect(d["template"] == "filebeat-9.5.5" and d["ilm_policy"] == "filebeat" and st == 200, f"{d}")
        return "its index template and ILM policy, as on start"

    arrives(s, "filebeat-9.5.5", setup)


def fluent_bit(s):
    cfg = config("fluent-bit.conf", SUBS)
    s.run("fluent-bit", ["-v", f"{cfg}:/fluent-bit/etc/fluent-bit.conf:ro", "-v", f"{LINES}:/data/app.log:ro", s.image], "512m")
    # The tail input keeps the line in `log`.
    arrives(s, "fluent-bit", field="log")


def vector(s):
    cfg = config("vector.yaml", SUBS)
    s.run("vector", ["-v", f"{cfg}:/etc/vector/vector.yaml:ro", "-v", f"{LINES}:/data/app.log:ro", s.image], "512m")
    arrives(s, "vector-*")


def logstash(s):
    cfg = config("logstash.conf", SUBS)
    s.run("logstash", ["-e", "LS_JAVA_OPTS=-Xms512m -Xmx512m", "-v", f"{cfg}:/usr/share/logstash/pipeline/logstash.conf:ro",
                       "-v", f"{LINES}:/data/app.log:ro", s.image], "2g")

    def stream():
        _, ds = http("GET", f"{ES}/_data_stream/logs-generic-default", auth=ROLL_ES)
        d = ds["data_streams"][0]
        return expect(d["template"] == "logs", f"{d}") and "the data stream from the built-in logs template"

    arrives(s, "logs-generic-default", stream)


TOOLS = {"kibana": kibana, "osd": osd, "grafana": grafana, "filebeat": filebeat, "fluent-bit": fluent_bit, "vector": vector, "logstash": logstash}


# ---------------------------------------------------------------------------------- main

def start_nodes(procs):
    """Starts the two nodes (into `procs` as each starts, so a failure here still stops them)."""
    dev = os.environ.get("SEARCH_DEV")
    if not dev:
        subprocess.run(["cargo", "build", "-q", "-p", "search-server", "--bin", "search-dev"], cwd=ROOT, check=True)
        meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT, check=True, capture_output=True, text=True).stdout)
        dev = os.path.join(meta["target_directory"], "debug/search-dev")
    for args, log in (([f"--listen=127.0.0.1:{PORT}"], "search-dev-es.log"),
                      ([f"--listen=127.0.0.1:{PORT + 1}", "--dialect", "opensearch"], "search-dev-os.log")):
        procs.append(subprocess.Popen([dev, *args], stdout=open(os.path.join(OUT, log), "w"), stderr=subprocess.STDOUT))
    wait_for("search-dev", lambda: http("GET", f"{ES}/")[0] == 200 and http("GET", f"{OS}/")[0] == 200, 60)
    # Users of the clusters' own security, made as a team makes them on a roll cluster (here as
    # the dev node's owner: a request without credentials): native users on the elasticsearch
    # dialect, Kibana's with the `kibana_system` role, and internal users on the opensearch one.
    for user, roles in (("kibana-server", ["kibana_system"]), ("tools", ["superuser"])):
        st, r = http("PUT", f"{ES}/_security/user/{user}", {"password": PASSWORD, "roles": roles})
        expect(st == 200, f"native user {user}: {st} {r}")
    st, r = http("PUT", f"{OS}/_plugins/_security/api/tenants/{TENANT}", {"description": "the tools matrix's team"})
    expect(st in (200, 201), f"tenant {TENANT}: {st} {r}")
    # A Dashboards user of the global tenant only (`kibana_user`'s index privileges).
    st, r = http("PUT", f"{OS}/_plugins/_security/api/roles/tools-global", {"tenant_permissions": [{"tenant_patterns": ["global_tenant"], "allowed_actions": ["kibana_all_write"]}]})
    expect(st in (200, 201), f"role tools-global: {st} {r}")
    for user, roles in (("kibanaserver", ["kibana_server"]), ("tools", ["all_access"]), ("tools-other", ["kibana_user", "tools-global"])):
        st, r = http("PUT", f"{OS}/_plugins/_security/api/internalusers/{user}", {"password": PASSWORD, "opendistro_security_roles": roles})
        expect(st in (200, 201), f"internal user {user}: {st} {r}")
    seed(ES)
    seed(OS)


def main():
    global TMP
    want = sys.argv[1:] or list(TOOLS)
    unknown = [t for t in want if t not in TOOLS]
    if unknown:
        sys.exit(f"tools: unknown {unknown}; known: {' '.join(TOOLS)}")
    os.makedirs(OUT, exist_ok=True)
    TMP = tempfile.mkdtemp(prefix=f"roll-tools-{ID}-")
    # A stop (SIGTERM, SIGINT) unwinds through the `finally`s: containers, nodes and TMP go.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    procs = []
    results = []
    try:
        start_nodes(procs)
        for t in want:
            s = Step(t)
            print(f"tools: {t} ({s.image})", flush=True)
            start = time.time()
            try:
                TOOLS[t](s)
            except Exception as e:  # noqa: BLE001 (a step that couldn't start is a failed check)
                s.checks.append(("runs", False, f"{type(e).__name__}: {e}"[:200], 0))
                print(f"  FAIL {t:<10} runs: {e}", flush=True)
            finally:
                s.cleanup()
            results.append((s, time.time() - start))
    finally:
        for p in procs:
            p.terminate()
        for p in procs:
            try:
                p.wait(timeout=30)
            except subprocess.TimeoutExpired:
                p.kill()
        shutil.rmtree(TMP, ignore_errors=True)
    print()
    print("| tool | image | check | result |")
    print("|---|---|---|---|")
    failed = 0
    for s, secs in results:
        for what, ok, detail, _ in s.checks:
            failed += not ok
            cell = lambda t: t.replace("|", "\\|")  # noqa: E731
            print(f"| {s.tool} | `{s.image.split('/')[-1]}` | {cell(what)} | {'pass' if ok else 'FAIL: ' + cell(detail)} |")
    print()
    print(f"tools: {sum(len(s.checks) for s, _ in results) - failed} checks passed, {failed} failed ({', '.join(f'{s.tool} {secs:.0f}s' for s, secs in results)})")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
