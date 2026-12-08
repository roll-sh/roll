#!/usr/bin/env python3
"""Searches on a node that bulk-indexes (docs/benchmarks/search.md, "Searches ahead of bulk"): a
top-10 match probed several times a second, first with nothing writing, then while bulk clients
index into the same shard, then with nothing writing again. `scripts/bench-search-busy.sh` runs it
against a search-dev pinned to its own CPUs.

    bench-search-busy.py <out.jsonl> <label>

env: URL (http://127.0.0.1:59322), WORKERS (8 bulk clients), BULK (5000 documents a bulk), RATE
(documents a second across the clients; 0: as fast as the server takes them), PRELOAD (documents
indexed and force-merged first: 2,000,000), IDLE_S (10), BUSY_S (30), PROBE_HZ (5), REFRESH
(`index.refresh_interval`: 1s), EXT_REFRESH_S (0: an extra client refreshes the index every so
many seconds, as a background refresh would), SHARDS (the index's primary shards: 1; a search
of several fans out onto the node's search pool, which bulk preparation also uses), SEARCHERS
(0: more clients searching back to back during the bulk, beside the probe; their latencies and
`_bulk`'s own `took` are reported).

The documents and the mapping are scripts/bench-search-size.py's access log.
"""
import http.client, importlib.util, json, multiprocessing as mp, os, random, re, sys, threading, time

sys.dont_write_bytecode = True
_spec = importlib.util.spec_from_file_location("size", os.path.join(os.path.dirname(os.path.abspath(__file__)), "bench-search-size.py"))
size = importlib.util.module_from_spec(_spec)
os.environ.setdefault("URL", "http://127.0.0.1:59322")
_spec.loader.exec_module(size)

HOST, PORT = size.HOST, size.PORT
WORKERS = int(os.environ.get("WORKERS", "8"))
BULK = int(os.environ.get("BULK", "5000"))
RATE = float(os.environ.get("RATE", "0"))
PRELOAD = int(os.environ.get("PRELOAD", "2000000"))
IDLE_S = float(os.environ.get("IDLE_S", "10"))
BUSY_S = float(os.environ.get("BUSY_S", "30"))
PROBE_HZ = float(os.environ.get("PROBE_HZ", "5"))
REFRESH = os.environ.get("REFRESH", "1s")
EXT_REFRESH_S = float(os.environ.get("EXT_REFRESH_S", "0"))
SHARDS = int(os.environ.get("SHARDS", "1"))
SEARCHERS = int(os.environ.get("SEARCHERS", "0"))
INDEX = "busy"
QUERY = json.dumps({"query": {"match": {"message": "POST /cart 503"}}, "size": 10})


def req(conn, method, path, body=None, ctype="application/json"):
    return size.req(conn, method, path, body, ctype)


def worker(i, go, stop, docs, rate, tooks):
    r = random.Random(2000 + i)
    conn = http.client.HTTPConnection(HOST, PORT, timeout=600)
    every = BULK * WORKERS / rate if rate else 0
    go.wait()
    due = time.time() + every * i / WORKERS
    took = []
    while not stop.is_set():
        if every:
            due += every
            time.sleep(max(0.0, due - time.time()))
        body = size.bulk(r, BULK)
        st, resp = req(conn, "POST", f"/{INDEX}/_bulk", body, "application/x-ndjson")
        if st != 200 or b'"errors":true' in resp[:64]:
            raise SystemExit(f"bulk failed: {st} {resp[:300]!r}")
        t = re.search(rb'"took":(\d+)', resp[:64])
        if t:
            took.append(int(t.group(1)))
        with docs.get_lock():
            docs.value += BULK
    tooks.put(took)


def bulk_phase(rate, secs, stop_on_docs=None, tooks=None):
    """Bulk clients for `secs` (or until `stop_on_docs`); returns (docs, seconds), and each
    `_bulk`'s `took` into `tooks` when given."""
    go, stop, docs, q = mp.Event(), mp.Event(), mp.Value("q", 0), mp.Queue()
    ws = [mp.Process(target=worker, args=(i, go, stop, docs, rate, q)) for i in range(WORKERS)]
    [w.start() for w in ws]
    t0 = time.time()
    go.set()
    while time.time() - t0 < secs and (stop_on_docs is None or docs.value < stop_on_docs):
        time.sleep(0.1)
    stop.set()
    took = [t for _ in ws for t in q.get()]
    [w.join() for w in ws]
    if tooks is not None:
        tooks.extend(took)
    return docs.value, time.time() - t0


def probe(secs, until=None):
    """text_match at PROBE_HZ for `secs` (or until `until` is set): (client ms, server took ms)."""
    conn = http.client.HTTPConnection(HOST, PORT, timeout=120)
    out = []
    end = time.time() + secs
    nxt = time.time()
    while (until is None and time.time() < end) or (until is not None and not until.is_set()):
        nxt += 1 / PROBE_HZ
        time.sleep(max(0.0, nxt - time.time()))
        t0 = time.time()
        st, b = req(conn, "POST", f"/{INDEX}/_search?request_cache=false", QUERY)
        ms = (time.time() - t0) * 1000
        if st != 200:
            raise SystemExit(f"search failed: {st} {b[:300]!r}")
        out.append((ms, json.loads(b)["took"]))
    return out


def searcher(until, out):
    """text_match back to back until `until` is set: client ms into `out`."""
    conn = http.client.HTTPConnection(HOST, PORT, timeout=120)
    while not until.is_set():
        t0 = time.time()
        st, b = req(conn, "POST", f"/{INDEX}/_search?request_cache=false", QUERY)
        if st != 200:
            raise SystemExit(f"search failed: {st} {b[:300]!r}")
        out.append((time.time() - t0) * 1000)


def summary(xs):
    ms = [x[0] for x in xs]
    took = [x[1] for x in xs]
    p = size.pct
    return {"n": len(xs), "p50": round(p(ms, 50), 1), "p90": round(p(ms, 90), 1), "p99": round(p(ms, 99), 1),
            "took_p50": p(took, 50), "took_p99": p(took, 99)}


def stats(conn):
    st, b = req(conn, "GET", f"/{INDEX}/_stats/segments,refresh,merge,docs")
    j = json.loads(b)["_all"]["primaries"]
    return {"docs": j["docs"]["count"], "segs": j["segments"]["count"], "refreshes": j["refresh"]["total"],
            "refresh_ms": j["refresh"]["total_time_in_millis"], "merges_cur": j["merges"]["current"]}


def main(out, label):
    conn = http.client.HTTPConnection(HOST, PORT, timeout=600)
    req(conn, "DELETE", f"/{INDEX}")
    m = json.loads(json.dumps(size.MAPPING))
    m["settings"]["index.refresh_interval"] = REFRESH
    m["settings"]["index.number_of_shards"] = SHARDS
    st, b = req(conn, "PUT", f"/{INDEX}", json.dumps(m))
    assert st == 200, b
    load = lambda: float(open("/proc/loadavg").read().split()[0])
    res = {"label": label, "shards": SHARDS, "rate": RATE, "refresh": REFRESH, "ext_refresh_s": EXT_REFRESH_S, "load_start": load()}
    n, s = bulk_phase(0, 600, PRELOAD)
    req(conn, "POST", f"/{INDEX}/_refresh")
    req(conn, "POST", f"/{INDEX}/_forcemerge?max_num_segments=1")
    req(conn, "POST", f"/{INDEX}/_refresh")
    res["preload"] = {"docs": n, "docs_s": round(n / s), **stats(conn)}
    res["idle_before"] = summary(probe(IDLE_S))
    before = stats(conn)
    stop_ext = threading.Event()
    def ext_refresh():
        c = http.client.HTTPConnection(HOST, PORT, timeout=600)
        while not stop_ext.wait(EXT_REFRESH_S):
            req(c, "POST", f"/{INDEX}/_refresh")
    if EXT_REFRESH_S:
        threading.Thread(target=ext_refresh, daemon=True).start()
    probes, done = [], threading.Event()
    pt = threading.Thread(target=lambda: probes.extend(probe(0, done)))
    pt.start()
    found = [[] for _ in range(SEARCHERS)]
    st_ = [threading.Thread(target=searcher, args=(done, found[i])) for i in range(SEARCHERS)]
    [t.start() for t in st_]
    t_busy = time.time()
    tooks = []
    n, s = bulk_phase(RATE, BUSY_S, tooks=tooks)
    done.set()
    pt.join()
    [t.join() for t in st_]
    stop_ext.set()
    after = stats(conn)
    res["busy"] = {**summary(probes), "docs_s": round(n / s), "t0": t_busy, "t1": t_busy + s, "segs_end": after["segs"],
                   "refreshes": after["refreshes"] - before["refreshes"], "refresh_ms": after["refresh_ms"] - before["refresh_ms"],
                   "bulk_took_p50": size.pct(tooks, 50) if tooks else None, "bulk_took_p99": size.pct(tooks, 99) if tooks else None}
    if SEARCHERS:
        ms = [x for f in found for x in f]
        res["busy"]["searchers"] = {"clients": SEARCHERS, "n": len(ms), "per_s": round(len(ms) / s, 1),
                                    "p50": round(size.pct(ms, 50), 1), "p99": round(size.pct(ms, 99), 1)}
    res["idle_after"] = summary(probe(IDLE_S))
    res["load_end"] = load()
    req(conn, "POST", f"/{INDEX}/_refresh")
    st, b = req(conn, "GET", f"/{INDEX}/_count")
    res["count_ok"] = json.loads(b)["count"] == res["preload"]["docs"] + n
    with open(out, "a") as f:
        f.write(json.dumps(res) + "\n")
    print(json.dumps(res), flush=True)
    req(conn, "DELETE", f"/{INDEX}")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
