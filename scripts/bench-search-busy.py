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
`_bulk`'s own `took` and client time are reported).

More knobs for the search pool's runs ("Searches first on the pool"):
- BULK_WORKERS (WORKERS): bulk clients during the busy phase (0: searchers only);
- BULK_REFRESH (none): `refresh=` on each `_bulk` of the busy phase (`wait_for`, `true`);
- SEARCH_SIZE (10), SEARCH_GZIP (0): the searchers' page size, and `Accept-Encoding: gzip`;
- TENANTS (0): with 2, the server is `search-dev --tenants 2` and every request carries its
  tenant's Basic auth: the index, its bulk and the probe are `t1`'s, and the searchers search an
  index of PRELOAD2 (300,000) documents of `t2`'s;
- QUIET (0): no bulk; a top-10 and a `size: 0` match are probed for IDLE_S each after the preload.

The documents and the mapping are scripts/bench-search-size.py's access log.
"""
import base64, http.client, importlib.util, json, multiprocessing as mp, os, queue, random, re, sys, threading, time

sys.dont_write_bytecode = True
_spec = importlib.util.spec_from_file_location("size", os.path.join(os.path.dirname(os.path.abspath(__file__)), "bench-search-size.py"))
size = importlib.util.module_from_spec(_spec)
os.environ.setdefault("URL", "http://127.0.0.1:59322")
_spec.loader.exec_module(size)

HOST, PORT = size.HOST, size.PORT
WORKERS = int(os.environ.get("WORKERS", "8"))
BULK_WORKERS = int(os.environ.get("BULK_WORKERS", str(WORKERS)))
BULK = int(os.environ.get("BULK", "5000"))
RATE = float(os.environ.get("RATE", "0"))
PRELOAD = int(os.environ.get("PRELOAD", "2000000"))
PRELOAD2 = int(os.environ.get("PRELOAD2", "300000"))
IDLE_S = float(os.environ.get("IDLE_S", "10"))
BUSY_S = float(os.environ.get("BUSY_S", "30"))
PROBE_HZ = float(os.environ.get("PROBE_HZ", "5"))
REFRESH = os.environ.get("REFRESH", "1s")
EXT_REFRESH_S = float(os.environ.get("EXT_REFRESH_S", "0"))
SHARDS = int(os.environ.get("SHARDS", "1"))
SEARCHERS = int(os.environ.get("SEARCHERS", "0"))
BULK_REFRESH = os.environ.get("BULK_REFRESH", "")
SEARCH_SIZE = int(os.environ.get("SEARCH_SIZE", "10"))
SEARCH_GZIP = os.environ.get("SEARCH_GZIP", "0") == "1"
TENANTS = int(os.environ.get("TENANTS", "0"))
QUIET = os.environ.get("QUIET", "0") == "1"
INDEX = "busy"
INDEX2 = "busy2"
MATCH = {"match": {"message": "POST /cart 503"}}
QUERY = json.dumps({"query": MATCH, "size": 10})
QUERY0 = json.dumps({"query": MATCH, "size": 0})


def auth(tenant):
    """The headers of `tenant` (`t1`, `t2`), none on a single-cluster server."""
    if not TENANTS:
        return {}
    return {"Authorization": "Basic " + base64.b64encode(f"{tenant}:{tenant}".encode()).decode()}


def req(conn, method, path, body=None, ctype="application/json", headers=None):
    h = {"Content-Type": ctype} if body is not None else {}
    h.update(headers or {})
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


def worker(i, go, stop, docs, rate, out, tenant, index, refresh):
    r = random.Random(2000 + i)
    conn = http.client.HTTPConnection(HOST, PORT, timeout=600)
    n = max(1, BULK_WORKERS)
    every = BULK * n / rate if rate else 0
    go.wait()
    due = time.time() + every * i / n
    took, ms = [], []
    path = f"/{index}/_bulk" + (f"?refresh={refresh}" if refresh else "")
    while not stop.is_set():
        if every:
            due += every
            time.sleep(max(0.0, due - time.time()))
        body = size.bulk(r, BULK)
        t0 = time.time()
        st, resp = req(conn, "POST", path, body, "application/x-ndjson", auth(tenant))
        ms.append((time.time() - t0) * 1000)
        if st != 200 or b'"errors":true' in resp[:64]:
            raise SystemExit(f"bulk failed: {st} {resp[:300]!r}")
        t = re.search(rb'"took":(\d+)', resp[:64])
        if t:
            took.append(int(t.group(1)))
        with docs.get_lock():
            docs.value += BULK
    out.put((took, ms))


def bulk_phase(rate, secs, stop_on_docs=None, tooks=None, clients=WORKERS, tenant="t1", index=INDEX, refresh=""):
    """`clients` bulk clients for `secs` (or until `stop_on_docs`); returns (docs, seconds), and
    each `_bulk`'s (`took`, client ms) into `tooks` when given. A client that fails fails the run."""
    go, stop, docs, q = mp.Event(), mp.Event(), mp.Value("q", 0), mp.Queue()
    ws = [mp.Process(target=worker, args=(i, go, stop, docs, rate, q, tenant, index, refresh)) for i in range(clients)]
    [w.start() for w in ws]
    t0 = time.time()
    go.set()
    while time.time() - t0 < secs and (stop_on_docs is None or docs.value < stop_on_docs):
        bad = [w.exitcode for w in ws if w.exitcode not in (None, 0)]
        if bad:
            stop.set()
            raise SystemExit(f"a bulk client failed (exit {bad})")
        time.sleep(0.1)
    stop.set()
    got = []
    while len(got) < len(ws):
        try:
            got.append(q.get(timeout=1))
        except queue.Empty:
            bad = [w.exitcode for w in ws if w.exitcode not in (None, 0)]
            if bad:
                [w.terminate() for w in ws]
                raise SystemExit(f"a bulk client failed (exit {bad})")
    [w.join() for w in ws]
    if tooks is not None:
        for took, ms in got:
            tooks[0].extend(took)
            tooks[1].extend(ms)
    return docs.value, time.time() - t0


def probe(secs, until=None, query=QUERY):
    """`query` at PROBE_HZ for `secs` (or until `until` is set): (client ms, server took ms)."""
    conn = http.client.HTTPConnection(HOST, PORT, timeout=120)
    out = []
    end = time.time() + secs
    nxt = time.time()
    while (until is None and time.time() < end) or (until is not None and not until.is_set()):
        nxt += 1 / PROBE_HZ
        time.sleep(max(0.0, nxt - time.time()))
        t0 = time.time()
        st, b = req(conn, "POST", f"/{INDEX}/_search?request_cache=false", query, headers=auth("t1"))
        ms = (time.time() - t0) * 1000
        if st != 200:
            raise SystemExit(f"search failed: {st} {b[:300]!r}")
        out.append((ms, json.loads(b)["took"]))
    return out


def searcher(until, out):
    """A match back to back until `until` is set: client ms into `out`."""
    conn = http.client.HTTPConnection(HOST, PORT, timeout=120)
    tenant, index = ("t2", INDEX2) if TENANTS else ("t1", INDEX)
    h = {**auth(tenant), **({"Accept-Encoding": "gzip"} if SEARCH_GZIP else {})}
    body = json.dumps({"query": MATCH, "size": SEARCH_SIZE})
    while not until.is_set():
        t0 = time.time()
        st, b = req(conn, "POST", f"/{index}/_search?request_cache=false", body, headers=h)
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
    st, b = req(conn, "GET", f"/{INDEX}/_stats/segments,refresh,merge,docs", headers=auth("t1"))
    j = json.loads(b)["_all"]["primaries"]
    return {"docs": j["docs"]["count"], "segs": j["segments"]["count"], "refreshes": j["refresh"]["total"],
            "refresh_ms": j["refresh"]["total_time_in_millis"], "merges_cur": j["merges"]["current"]}


def create(conn, tenant, index):
    req(conn, "DELETE", f"/{index}", headers=auth(tenant))
    m = json.loads(json.dumps(size.MAPPING))
    m["settings"]["index.refresh_interval"] = REFRESH
    m["settings"]["index.number_of_shards"] = SHARDS
    st, b = req(conn, "PUT", f"/{index}", json.dumps(m), headers=auth(tenant))
    assert st == 200, b


def merged(conn, tenant, index):
    for path in ("_refresh", "_forcemerge?max_num_segments=1", "_refresh"):
        req(conn, "POST", f"/{index}/{path}", headers=auth(tenant))


def main(out, label):
    conn = http.client.HTTPConnection(HOST, PORT, timeout=600)
    create(conn, "t1", INDEX)
    load = lambda: float(open("/proc/loadavg").read().split()[0])
    res = {"label": label, "shards": SHARDS, "rate": RATE, "refresh": REFRESH, "ext_refresh_s": EXT_REFRESH_S,
           "bulk_refresh": BULK_REFRESH, "tenants": TENANTS, "load_start": load()}
    n, s = bulk_phase(0, 600, PRELOAD)
    merged(conn, "t1", INDEX)
    res["preload"] = {"docs": n, "docs_s": round(n / s), **stats(conn)}
    if TENANTS and SEARCHERS:
        create(conn, "t2", INDEX2)
        bulk_phase(0, 600, PRELOAD2, tenant="t2", index=INDEX2)
        merged(conn, "t2", INDEX2)
    if QUIET:
        res["quiet"] = {"top10": summary(probe(IDLE_S)), "size0": summary(probe(IDLE_S, query=QUERY0))}
        n = 0
    else:
        res["idle_before"] = summary(probe(IDLE_S))
        before = stats(conn)
        stop_ext = threading.Event()
        def ext_refresh():
            c = http.client.HTTPConnection(HOST, PORT, timeout=600)
            while not stop_ext.wait(EXT_REFRESH_S):
                req(c, "POST", f"/{INDEX}/_refresh", headers=auth("t1"))
        if EXT_REFRESH_S:
            threading.Thread(target=ext_refresh, daemon=True).start()
        probes, done = [], threading.Event()
        pt = threading.Thread(target=lambda: probes.extend(probe(0, done)))
        pt.start()
        found = [[] for _ in range(SEARCHERS)]
        st_ = [threading.Thread(target=searcher, args=(done, found[i])) for i in range(SEARCHERS)]
        [t.start() for t in st_]
        t_busy = time.time()
        tooks = ([], [])
        n, s = bulk_phase(RATE, BUSY_S, tooks=tooks, clients=BULK_WORKERS, refresh=BULK_REFRESH)
        done.set()
        pt.join()
        [t.join() for t in st_]
        stop_ext.set()
        after = stats(conn)
        pct = lambda xs, p: round(size.pct(xs, p), 1) if xs else None
        res["busy"] = {**summary(probes), "docs_s": round(n / s), "t0": t_busy, "t1": t_busy + s, "segs_end": after["segs"],
                       "refreshes": after["refreshes"] - before["refreshes"], "refresh_ms": after["refresh_ms"] - before["refresh_ms"],
                       "bulk_took_p50": pct(tooks[0], 50), "bulk_took_p99": pct(tooks[0], 99),
                       "bulk_ms_p50": pct(tooks[1], 50), "bulk_ms_p99": pct(tooks[1], 99)}
        if SEARCHERS:
            ms = [x for f in found for x in f]
            res["busy"]["searchers"] = {"clients": SEARCHERS, "size": SEARCH_SIZE, "gzip": SEARCH_GZIP, "n": len(ms),
                                        "per_s": round(len(ms) / s, 1), "p50": pct(ms, 50), "p99": pct(ms, 99)}
        res["idle_after"] = summary(probe(IDLE_S))
    res["load_end"] = load()
    req(conn, "POST", f"/{INDEX}/_refresh", headers=auth("t1"))
    st, b = req(conn, "GET", f"/{INDEX}/_count", headers=auth("t1"))
    res["count_ok"] = json.loads(b)["count"] == res["preload"]["docs"] + n
    with open(out, "a") as f:
        f.write(json.dumps(res) + "\n")
    print(json.dumps(res), flush=True)
    req(conn, "DELETE", f"/{INDEX}", headers=auth("t1"))
    if TENANTS and SEARCHERS:
        req(conn, "DELETE", f"/{INDEX2}", headers=auth("t2"))


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
