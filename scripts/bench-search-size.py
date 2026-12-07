#!/usr/bin/env python3
"""roll search's size ceiling (docs/benchmarks/search.md, "Size ceiling"): one index grown by bulk
indexing until a time cap, sampled every 5 s, with short query benches at store-size checkpoints,
then cold starts at the final size. `scripts/bench-search-size.sh` runs it against a search-dev
with a CPU set and a memory limit.

    bench-search-size.py run <out-dir> <server-pid> <server-cgroup-dir> <server-cpus> <data-dir>
    bench-search-size.py coldstart <label> <unix time the server was started>
    bench-search-size.py bench <out-dir> <label>   (a loaded server, once its merges are done)
    bench-search-size.py summary <out-dir>

run's env: URL (http://127.0.0.1:59321), WORKERS (8 bulk clients), BULK (5000 documents a bulk),
CAP_S (1020 s of indexing), CHECKPOINTS_GIB (1,2,4,8,16: pause and bench when the store passes
each), BENCH_S (10 s at 1 and at 8 query clients), MAX_DATA_GIB (30) and MIN_FREE_GIB (60): stop
indexing once the data directory passes the one or the disk's free space drops below the other, RATE (documents a second across the clients;
0, the default: as fast as the server takes them), SHARDS (the index's primary shards: 1).

The documents are scripts/bench-search-ecs.py's access log (about 450 bytes of JSON each), with
real-time timestamps, generated as they're sent.
"""
import glob, http.client, json, multiprocessing as mp, os, random, socket, subprocess, sys, threading, time

PATHS = ["/", "/api/orders", "/api/users/%d", "/static/app.js", "/login", "/search?q=%d", "/cart"]
AGENTS = ["Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0 Safari/537.36",
          "curl/8.10.1", "Go-http-client/2.0", "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X)"]
STATUS = [200] * 20 + [201, 204, 301, 304, 400, 401, 403, 404, 404, 500, 503]
METHODS = ["GET"] * 8 + ["POST", "PUT", "DELETE"]
DOMAINS = ["shop.example.com", "api.example.com"]
T = ('{"@timestamp":%d,"host":{"name":"web-%02d","ip":"10.0.%d.%d"},"source":{"ip":"%d.%d.%d.%d","port":%d},'
     '"http":{"request":{"method":"%s"},"response":{"status_code":%d,"body":{"bytes":%d}}},'
     '"url":{"path":"%s","domain":"%s"},"user_agent":{"original":"%s"},'
     '"event":{"duration":%d,"dataset":"nginx.access","outcome":"%s"},"message":"%s %s %d"}\n')
ACTION = '{"create":{}}\n'

def bulk(r, n):
    ri = r.randint; ch = r.choice
    now = int(time.time() * 1000)
    out = []
    for _ in range(n):
        p = ch(PATHS)
        if "%d" in p:
            p = p % ri(1, 100000)
        st = ch(STATUS)
        out.append(ACTION)
        out.append(T % (now - ri(0, 999), ri(1, 40), ri(0, 3), ri(1, 254), ri(1, 254), ri(1, 254), ri(1, 254), ri(1, 254), ri(1024, 65535),
                        ch(METHODS), st, ri(0, 200000), p, ch(DOMAINS), ch(AGENTS), ri(100_000, 900_000_000),
                        "success" if st < 400 else "failure", ch(("GET", "POST")), p, st))
    return "".join(out).encode()

MAPPING = {
    "settings": {"index.number_of_shards": 1, "index.number_of_replicas": 0},
    "mappings": {"dynamic": "strict", "properties": {
        "@timestamp": {"type": "date"},
        "host": {"properties": {"name": {"type": "keyword"}, "ip": {"type": "ip"}}},
        "source": {"properties": {"ip": {"type": "ip"}, "port": {"type": "long"}}},
        "http": {"properties": {"request": {"properties": {"method": {"type": "keyword"}}},
                                "response": {"properties": {"status_code": {"type": "long"}, "body": {"properties": {"bytes": {"type": "long"}}}}}}},
        "url": {"properties": {"path": {"type": "keyword"}, "domain": {"type": "keyword"}}},
        "user_agent": {"properties": {"original": {"type": "keyword", "fields": {"text": {"type": "match_only_text"}}}}},
        "event": {"properties": {"duration": {"type": "long"}, "dataset": {"type": "keyword"}, "outcome": {"type": "keyword"}}},
        "message": {"type": "match_only_text"},
    }},
}

URL = os.environ.get("URL", "http://127.0.0.1:59321")
HOST, PORT = URL.split("//")[1].split(":")
PORT = int(PORT)
WORKERS = int(os.environ.get("WORKERS", "8"))
BULK = int(os.environ.get("BULK", "5000"))
CAP_S = float(os.environ.get("CAP_S", "1020"))
CHECKPOINTS = [float(x) for x in os.environ.get("CHECKPOINTS_GIB", "1,2,4,8,16").split(",")]
BENCH_S = float(os.environ.get("BENCH_S", "10"))
RATE = float(os.environ.get("RATE", "0"))
MAX_DATA_GIB = float(os.environ.get("MAX_DATA_GIB", "30"))
MIN_FREE_GIB = float(os.environ.get("MIN_FREE_GIB", "60"))
SHARDS = int(os.environ.get("SHARDS", "1"))
MAPPING["settings"]["index.number_of_shards"] = SHARDS
INDEX = "logs"


def req(conn, method, path, body=None, ctype="application/json"):
    h = {"Content-Type": ctype} if body is not None else {}
    for attempt in (0, 1):
        try:
            conn.request(method, path, body=body, headers=h)
            r = conn.getresponse()
            return r.status, r.read()
        except (http.client.RemoteDisconnected, ConnectionResetError, BrokenPipeError):
            # The server closed an idle keep-alive connection: reconnect once.
            conn.close()
            if attempt:
                raise


def worker(i, go, stop, docs, errs, inflight, out):
    r = random.Random(1000 + i)
    conn = http.client.HTTPConnection(HOST, PORT, timeout=600)
    every = BULK * WORKERS / RATE if RATE else 0
    due = time.time() + every * i / WORKERS
    with open(out, "w", buffering=1) as f:
        while not stop.is_set():
            if not go.is_set():
                go.wait(0.2)
                due = time.time()
                continue
            if every:
                due += every
                time.sleep(max(0.0, due - time.time()))
            body = bulk(r, BULK)
            with inflight.get_lock():
                inflight.value += 1
            t0 = time.time()
            try:
                st, resp = req(conn, "POST", f"/{INDEX}/_bulk", body, "application/x-ndjson")
                bad = 0
                if st != 200:
                    bad = BULK
                elif b'"errors":true' in resp[:64]:
                    bad = sum(1 for it in json.loads(resp)["items"] if "error" in it.get("create", {}))
            except Exception as e:  # noqa: BLE001
                st, bad = -1, BULK
                f.write(f"# {time.time():.3f} {e!r}\n")
                conn = http.client.HTTPConnection(HOST, PORT, timeout=600)
            t1 = time.time()
            with inflight.get_lock():
                inflight.value -= 1
            with docs.get_lock():
                docs.value += BULK - bad
            with errs.get_lock():
                errs.value += bad
            f.write(f"{t1:.3f} {(t1 - t0) * 1000:.1f} {st} {BULK - bad} {bad}\n")


# A logs workload: what Discover and a dashboard run. "recent" queries cover a fixed time window, "all"
# ones every document; request_cache=false so a paused index doesn't answer from the cache.
def queries(now_ms):
    return {
        "discover_60s": {"query": {"range": {"@timestamp": {"gte": now_ms - 60_000}}}, "sort": [{"@timestamp": "desc"}], "size": 50},
        "text_match": {"query": {"match": {"message": "POST /cart 503"}}, "size": 10},
        "filter_count": {"size": 0, "track_total_hits": True, "query": {"bool": {"filter": [{"term": {"http.response.status_code": 500}}, {"term": {"host.name": "web-07"}}]}}},
        "agg_recent_5m": {"size": 0, "query": {"range": {"@timestamp": {"gte": now_ms - 300_000}}},
                          "aggs": {"h": {"date_histogram": {"field": "@timestamp", "fixed_interval": "10s"}, "aggs": {"s": {"terms": {"field": "http.response.status_code"}}}}}},
        "agg_terms_all": {"size": 0, "aggs": {"d": {"terms": {"field": "url.domain"}}, "s": {"terms": {"field": "http.response.status_code", "size": 20}}}},
        "agg_histo_all": {"size": 0, "aggs": {"h": {"date_histogram": {"field": "@timestamp", "fixed_interval": "1m"}, "aggs": {"d": {"avg": {"field": "event.duration"}}}}}},
    }


def run_query(conn, name, body):
    t0 = time.time()
    st, resp = req(conn, "POST", f"/{INDEX}/_search?request_cache=false", json.dumps(body))
    ms = (time.time() - t0) * 1000
    ok = st == 200
    hits = None
    if ok:
        j = json.loads(resp)
        tot = j["hits"]["total"]["value"] if isinstance(j["hits"].get("total"), dict) else None
        aggs = j.get("aggregations") or {}
        agg_sum = sum(b["doc_count"] for b in aggs["s"]["buckets"]) if "s" in aggs and "buckets" in aggs["s"] else None
        hits = (tot, len(j["hits"]["hits"]), j.get("took"), agg_sum)
    return ms, ok, hits


def pct(xs, p):
    if not xs:
        return None
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(p / 100 * len(xs)))]


def bench(conc, secs, seed):
    """`conc` threads loop over the mix in seeded random order for `secs`."""
    res, lock, end = {}, threading.Lock(), time.time() + secs
    def th(k):
        r = random.Random(seed * 100 + k)
        conn = http.client.HTTPConnection(HOST, PORT, timeout=120)
        while time.time() < end:
            qs = queries(int(time.time() * 1000))
            name = r.choice(sorted(qs))
            ms, ok, hits = run_query(conn, name, qs[name])
            with lock:
                res.setdefault(name, []).append((ms, ok, hits))
    ts = [threading.Thread(target=th, args=(k,)) for k in range(conc)]
    t0 = time.time()
    [t.start() for t in ts]
    [t.join() for t in ts]
    wall = time.time() - t0
    n = sum(len(v) for v in res.values())
    out = {"conc": conc, "secs": round(wall, 1), "qps": round(n / wall, 1), "per": {}}
    for name, v in sorted(res.items()):
        ms = [x[0] for x in v]
        out["per"][name] = {"n": len(v), "fail": sum(1 for x in v if not x[1]), "p50": round(pct(ms, 50), 1), "p99": round(pct(ms, 99), 1),
                            "sample": v[-1][2]}
    return out


class Sampler:
    def __init__(self, pid, cg, cpus, data):
        self.pid, self.cg, self.data = pid, cg, data
        self.cpus = set()
        for part in cpus.split(","):
            a, _, b = part.partition("-")
            self.cpus.update(range(int(a), int(b or a) + 1))
        self.last = None

    def cpu_busy(self):
        busy = 0
        for line in open("/proc/stat"):
            if line.startswith("cpu") and line[3].isdigit():
                f = line.split()
                if int(f[0][3:]) in self.cpus:
                    v = list(map(int, f[1:]))
                    busy += sum(v) - v[3] - v[4]  # minus idle, iowait
        return busy / os.sysconf("SC_CLK_TCK")

    def cg_usage(self):
        for line in open(f"{self.cg}/cpu.stat"):
            if line.startswith("usage_usec"):
                return int(line.split()[1]) / 1e6

    def mem(self):
        st = dict(l.split() for l in open(f"{self.cg}/memory.stat"))
        rss = 0
        for line in open(f"/proc/{self.pid}/status"):
            if line.startswith(("VmRSS", "RssAnon", "VmHWM")):
                k, v = line.split()[:2]
                if k == "RssAnon:":
                    rss = int(v) * 1024
        return {"cg_current": int(open(f"{self.cg}/memory.current").read()), "cg_anon": int(st["anon"]), "cg_file": int(st["file"]),
                "rss_anon": rss, "cg_peak": int(open(f"{self.cg}/memory.peak").read()) if os.path.exists(f"{self.cg}/memory.peak") else None}

    def sample(self):
        t = time.time()
        busy, own = self.cpu_busy(), self.cg_usage()
        d = {}
        if self.last:
            dt = t - self.last[0]
            d = {"own_cores": round((own - self.last[2]) / dt, 2), "foreign_cores_on_server_cpus": round(max(0.0, (busy - self.last[1]) - (own - self.last[2])) / dt, 2)}
        self.last = (t, busy, own)
        return d


def stats(conn):
    st, b = req(conn, "GET", f"/{INDEX}/_stats/store,segments,translog,merge,docs,refresh,flush?level=shards")
    j = json.loads(b)
    per = [s[0] for s in j["indices"][INDEX]["shards"].values()] if SHARDS > 1 else []
    j = j["_all"]["primaries"]
    return {"shard_segs": [s["segments"]["count"] for s in per], "shard_merges": [s["merges"]["current"] for s in per],
            "store": j["store"]["size_in_bytes"], "docs": j["docs"]["count"], "segs": j["segments"]["count"], "seg_mem": j["segments"].get("memory_in_bytes"),
            "vmap": j["segments"].get("version_map_memory_in_bytes"), "translog": j["translog"].get("size_in_bytes"),
            "uncommitted": j["translog"].get("uncommitted_size_in_bytes"), "merges_cur": j["merges"]["current"], "merges_total": j["merges"]["total"],
            "merged_bytes": j["merges"]["total_size_in_bytes"], "flushes": j["flush"]["total"], "refreshes": j["refresh"]["total"]}


def du(path):
    out = {}
    for sub in sorted(os.listdir(path)):
        p = os.path.join(path, sub)
        out[sub] = int(subprocess.run(["du", "-sb", p], capture_output=True, text=True).stdout.split()[0] or 0)
    return out


def main_run(out, pid, cg, cpus, data):
    stop = mp.Event()
    try:
        _run(out, pid, cg, cpus, data, stop)
    finally:
        stop.set()  # a controller that fails must not leave the clients indexing


def _run(out, pid, cg, cpus, data, stop):
    os.makedirs(out, exist_ok=True)
    log = open(os.path.join(out, "samples.jsonl"), "a", buffering=1)
    def emit(kind, **kw):
        kw = {"kind": kind, "t": round(time.time(), 1), "load1": float(open("/proc/loadavg").read().split()[0]), **kw}
        log.write(json.dumps(kw) + "\n")
        print(json.dumps(kw), flush=True)
    conn = http.client.HTTPConnection(HOST, PORT, timeout=600)
    st, b = req(conn, "PUT", f"/{INDEX}", json.dumps(MAPPING))
    emit("create", status=st, body=b[:200].decode())
    go = mp.Event()
    docs, errs, inflight = mp.Value("q", 0), mp.Value("q", 0), mp.Value("i", 0)
    ws = [mp.Process(target=worker, args=(i, go, stop, docs, errs, inflight, os.path.join(out, f"bulk-{i}.log"))) for i in range(WORKERS)]
    [w.start() for w in ws]
    sampler = Sampler(int(pid), cg, cpus, data)
    sampler.sample()
    # A probe: one query a second, through the mix, while indexing runs.
    probe_stop = threading.Event()
    def probe():
        pc = http.client.HTTPConnection(HOST, PORT, timeout=120)
        names = sorted(queries(0))
        k = 0
        while not probe_stop.is_set():
            if go.is_set():
                name = names[k % len(names)]
                k += 1
                ms, ok, hits = run_query(pc, name, queries(int(time.time() * 1000))[name])
                emit("probe", q=name, ms=round(ms, 1), ok=ok, hits=hits, docs_acked=docs.value)
            time.sleep(1)
    pt = threading.Thread(target=probe, daemon=True)
    t_start = time.time()
    ingest_s = 0.0
    go.set()
    pt.start()
    next_cp = 0
    last_docs, last_t, last_du = 0, time.time(), 0
    while ingest_s < CAP_S and next_cp <= len(CHECKPOINTS):
        time.sleep(5)
        now = time.time()
        ingest_s += now - last_t
        s = stats(conn)
        rate = (docs.value - last_docs) / (now - last_t)
        last_docs, last_t = docs.value, now
        extra = {}
        if now - last_du > 30:
            extra["du"] = du(data)
            last_du = now
            free = __import__("shutil").disk_usage(data).free
            if sum(extra["du"].values()) > MAX_DATA_GIB * (1 << 30) or free < MIN_FREE_GIB * (1 << 30):
                emit("data_cap", du=extra["du"], disk_free=free)
                break
        emit("sample", ingest_s=round(ingest_s), docs_acked=docs.value, errors=errs.value, rate=round(rate), **s, **sampler.mem(), **sampler.sample(), **extra)
        if errs.value:
            emit("errors", errors=errs.value)
        if next_cp < len(CHECKPOINTS) and s["store"] >= CHECKPOINTS[next_cp] * (1 << 30):
            checkpoint(f"{CHECKPOINTS[next_cp]:g}GiB", go, inflight, conn, sampler, emit, data)
            next_cp += 1
            last_t = time.time()
            last_docs = docs.value
        if next_cp == len(CHECKPOINTS):
            break
    checkpoint("end", go, inflight, conn, sampler, emit, data)
    stop.set()
    probe_stop.set()
    [w.join() for w in ws]
    st, b = req(conn, "POST", f"/{INDEX}/_refresh")
    st, b = req(conn, "GET", f"/{INDEX}/_count")
    emit("final", docs_acked=docs.value, errors=errs.value, count=json.loads(b).get("count"), wall_s=round(time.time() - t_start), ingest_s=round(ingest_s))


def checkpoint(label, go, inflight, conn, sampler, emit, data):
    go.clear()
    while inflight.value:
        time.sleep(0.1)
    req(conn, "POST", f"/{INDEX}/_refresh")
    time.sleep(1)
    sampler.sample()
    s = stats(conn)
    emit("checkpoint", label=label, **s, **sampler.mem(), du=du(data))
    for conc in (1, 8):
        r = bench(conc, BENCH_S, len(label) * 10 + conc)
        emit("bench", label=label, **r, **sampler.sample(), **sampler.mem())
    go.set()



def main_bench(out, label):
    """The checkpoint bench on a server nobody writes to, after its merges finish (a checkpoint's
    bench shares the CPUs with the merges the indexing left running)."""
    conn = http.client.HTTPConnection(HOST, PORT, timeout=600)
    t0 = time.time()
    while (s := stats(conn))["merges_cur"]:
        time.sleep(2)
    for name, body in queries(int(time.time() * 1000)).items():
        run_query(conn, name, body)  # wake and warm every field once
    log = open(os.path.join(out, "samples.jsonl"), "a", buffering=1)
    load = lambda: float(open("/proc/loadavg").read().split()[0])
    for kw in [{"kind": "checkpoint", "label": label, "merge_wait_s": round(time.time() - t0), **s}] + \
              [{"kind": "bench", "label": label, **bench(conc, BENCH_S, len(label) * 10 + conc)} for conc in (1, 8)]:
        kw = {**kw, "t": round(time.time(), 1), "load1": load()}
        log.write(json.dumps(kw) + "\n")
        print(json.dumps(kw), flush=True)


def main_coldstart(label, t0):
    t0 = float(t0)
    while True:
        try:
            socket.create_connection((HOST, PORT), timeout=1).close(); break
        except OSError:
            time.sleep(0.005)
    t_listen = time.time()
    c = http.client.HTTPConnection(HOST, PORT, timeout=900)
    out = {"label": label, "listen_ms": round((t_listen - t0) * 1000)}
    seq = [("text_match_1", {"query": {"match": {"message": "POST /cart 503"}}, "size": 10}),
           ("text_match_2", {"query": {"match": {"message": "POST /cart 503"}}, "size": 10}),
           ("agg_terms_all_1", {"size": 0, "aggs": {"s": {"terms": {"field": "http.response.status_code", "size": 20}}}}),
           ("agg_terms_all_2", {"size": 0, "aggs": {"s": {"terms": {"field": "http.response.status_code", "size": 20}}}})]
    for name, body in seq:
        t = time.time()
        c.request("POST", "/logs/_search?request_cache=false", body=json.dumps(body), headers={"Content-Type": "application/json"})
        r = c.getresponse(); b = r.read()
        j = json.loads(b)
        out[name] = {"ms": round((time.time() - t) * 1000, 1), "status": r.status, "total": j.get("hits", {}).get("total")}
    t = time.time()
    c.request("POST", "/logs/_doc", body=json.dumps({"@timestamp": int(time.time()*1000), "message": "GET / 200"}), headers={"Content-Type": "application/json"})
    r = c.getresponse(); r.read()
    out["first_write_ms"] = round((time.time() - t) * 1000, 1); out["first_write_status"] = r.status
    out["load1"] = float(open("/proc/loadavg").read().split()[0])
    print(json.dumps(out), flush=True)


def main_summary(out):
    rows = [json.loads(l) for l in open(os.path.join(out, "samples.jsonl"))]
    G = 1 << 30
    M = 1 << 20

    print("## growth (every ~60 s of ingest)")
    print("| ingest s | docs (M) | store GiB | rate docs/s (last 5 s) | rate (last 60 s) | segs | segs per shard | merges cur | anon MiB | file MiB | own cores | foreign cores | load1 |")
    samples = [r for r in rows if r["kind"] == "sample"]
    last = None
    for r in samples:
        if last is None or r["ingest_s"] - last["ingest_s"] >= 60 or r is samples[-1]:
            r60 = (r["docs_acked"] - last["docs_acked"]) / max(1, r["ingest_s"] - last["ingest_s"]) if last else r["rate"]
            print(f"| {r['ingest_s']} | {r['docs_acked'] / 1e6:.1f} | {r['store'] / G:.2f} | {r['rate']:,} | {r60:,.0f} | {r['segs']} | {r.get('shard_segs') or '-'} | {r['merges_cur']} | {r['cg_anon'] / M:.0f} | {r['cg_file'] / M:.0f} | {r.get('own_cores')} | {r.get('foreign_cores_on_server_cpus')} | {r['load1']} |")
            last = r
    mx = max(samples, key=lambda r: r["cg_anon"])
    print(f"\npeak anon {mx['cg_anon'] / M:.0f} MiB at {mx['ingest_s']} s; peak translog {max(r['translog'] or 0 for r in samples) / M:.0f} MiB; "
          f"peak uncommitted {max(r['uncommitted'] or 0 for r in samples) / M:.0f} MiB; seg_mem last {samples[-1]['seg_mem']}; vmap max {max(r['vmap'] or 0 for r in samples)}")
    dus = [r for r in rows if "du" in r]
    if dus:
        print("du last:", {k: f"{v / G:.2f} GiB" for k, v in dus[-1]["du"].items()})
    print("errors:", samples[-1]["errors"])

    print("\n## checkpoints (ingest paused)")
    for r in rows:
        if r["kind"] == "checkpoint":
            print(f"- {r['label']}: docs {r['docs'] / 1e6:.1f} M, store {r['store'] / G:.2f} GiB, segs {r['segs']} {r.get('shard_segs') or ''}, anon {r.get('cg_anon', 0) / M:.0f} MiB, merge wait {r.get('merge_wait_s')} s, load {r['load1']}")
        if r["kind"] == "bench":
            print(f"  - conc {r['conc']}: {r['qps']} q/s over {r['secs']} s, own cores {r.get('own_cores')}, foreign {r.get('foreign_cores_on_server_cpus')}, load {r['load1']}")
            for q, v in r["per"].items():
                print(f"    - {q}: n {v['n']} fail {v['fail']} p50 {v['p50']} p99 {v['p99']} sample {v['sample']}")

    print("\n## probe during ingest (ms), by store band")
    bands = [(0, 1), (1, 2), (2, 4), (4, 8), (8, 16), (16, 64)]
    store_at = [(r["t"], r["store"]) for r in samples]
    def store_for(t):
        s = 0
        for tt, st in store_at:
            if tt <= t:
                s = st
        return s
    by = {}
    for r in rows:
        if r["kind"] == "probe":
            gib = store_for(r["t"]) / G
            b = next(f"{a}-{c}" for a, c in bands if a <= gib < c)
            by.setdefault(r["q"], {}).setdefault(b, []).append(r["ms"])
    for q, d in sorted(by.items()):
        parts = []
        for a, c in bands:
            v = sorted(d.get(f"{a}-{c}", []))
            if v:
                parts.append(f"{a}-{c} GiB: p50 {v[len(v) // 2]:.0f} max {v[-1]:.0f} (n {len(v)})")
        print(f"- {q}: " + "; ".join(parts))

    print("\n## bulk latency by minute (ms)")
    lat = []
    for f in glob.glob(os.path.join(out, "bulk-*.log")):
        for l in open(f):
            if not l.startswith("#"):
                t, ms, st, ok, bad = l.split()
                lat.append((float(t), float(ms)))
    lat.sort()
    if lat:
        t0 = lat[0][0]
        mins = {}
        for t, ms in lat:
            mins.setdefault(int((t - t0) // 120), []).append(ms)
        for m, v in sorted(mins.items()):
            v.sort()
            print(f"- {m * 2}-{m * 2 + 2} min wall: n {len(v)} p50 {v[len(v) // 2]:.0f} p99 {v[int(len(v) * 0.99)]:.0f} max {v[-1]:.0f}")
    for r in rows:
        if r["kind"] == "final":
            print("\nfinal:", r)


if __name__ == "__main__":
    cmd, args = sys.argv[1], sys.argv[2:]
    {"run": main_run, "bench": main_bench, "coldstart": main_coldstart, "summary": main_summary}[cmd](*args)
