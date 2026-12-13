#!/usr/bin/env python3
"""Several tenants on one node (docs/benchmarks/search.md, "Several tenants"): `search-dev
--tenants N` serves clusters t1…tN under rolld's node limits, and this drives them.
`scripts/bench-search-fairness.sh` runs it against a search-dev pinned to its own CPUs.

    bench-search-fairness.py <out-dir> <server-pid> <server-cgroup-dir> <server-cpus> <node stats file>

Phases, each tenant with its own one-shard index of scripts/bench-search-size.py's access log:

1. **all**: every tenant bulk-indexes as fast as the node takes it for ALL_S seconds, each with
   WORKERS clients; a top-10 match is probed on every tenant at PROBE_HZ meanwhile. Per-tenant
   throughput says whether the node shares its writes fairly.
2. **idle**: nothing writes; the probe runs on every tenant for IDLE_S seconds (the baseline).
3. **flood**: t1 alone bulk-indexes with FLOOD_WORKERS clients for FLOOD_S seconds while the
   others are probed: a quiet tenant's search latency while another one floods.

env: URL (http://127.0.0.1:59323), TENANTS (4), WORKERS (4 bulk clients a tenant), FLOOD_WORKERS
(8), BULK (5000 documents a bulk), ALL_S (90), IDLE_S (10), FLOOD_S (45), PROBE_HZ (2 a tenant).

Every 5 s it records each tenant's acknowledged documents, segments and indexing throttle
(`is_throttled`, `throttle_time_in_millis`), the node's merge budget
(lent pool threads, shards merging, reserved bytes against its memory limit, from search-dev's
`--stats-file`), its running slots, and the server's memory and CPU. At the end each tenant's
`_count` is checked against its acknowledged documents.
"""
import base64, http.client, importlib.util, json, multiprocessing as mp, os, random, sys, threading, time

sys.dont_write_bytecode = True
os.environ.setdefault("URL", "http://127.0.0.1:59323")
_spec = importlib.util.spec_from_file_location("size", os.path.join(os.path.dirname(os.path.abspath(__file__)), "bench-search-size.py"))
size = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(size)

HOST, PORT = size.HOST, size.PORT
TENANTS = int(os.environ.get("TENANTS", "4"))
WORKERS = int(os.environ.get("WORKERS", "4"))
FLOOD_WORKERS = int(os.environ.get("FLOOD_WORKERS", "8"))
BULK = int(os.environ.get("BULK", "5000"))
ALL_S = float(os.environ.get("ALL_S", "90"))
IDLE_S = float(os.environ.get("IDLE_S", "10"))
FLOOD_S = float(os.environ.get("FLOOD_S", "45"))
PROBE_HZ = float(os.environ.get("PROBE_HZ", "2"))
INDEX = "logs"
QUERY = json.dumps({"query": {"match": {"message": "POST /cart 503"}}, "size": 10})
NAMES = [f"t{i}" for i in range(1, TENANTS + 1)]


def auth(t):
    return "Basic " + base64.b64encode(f"{t}:{t}".encode()).decode()


class Client:
    """One keep-alive connection as tenant `t`."""

    def __init__(self, t, timeout=600):
        self.t, self.timeout = t, timeout
        self.conn = http.client.HTTPConnection(HOST, PORT, timeout=timeout)

    def req(self, method, path, body=None, ctype="application/json"):
        h = {"Authorization": auth(self.t)}
        if body is not None:
            h["Content-Type"] = ctype
        for attempt in (0, 1):
            try:
                self.conn.request(method, path, body=body, headers=h)
                r = self.conn.getresponse()
                return r.status, r.read()
            except (http.client.RemoteDisconnected, ConnectionResetError, BrokenPipeError):
                self.conn.close()
                if attempt:
                    raise


def worker(t, i, go, stop, docs, errs):
    r = random.Random(f"{t}-{i}")
    c = Client(t)
    while not stop.is_set():
        if not go.is_set():
            go.wait(0.2)
            continue
        body = size.bulk(r, BULK)
        try:
            st, resp = c.req("POST", f"/{INDEX}/_bulk", body, "application/x-ndjson")
            bad = BULK if st != 200 else (sum(1 for it in json.loads(resp)["items"] if "error" in it.get("create", {})) if b'"errors":true' in resp[:64] else 0)
        except Exception:  # noqa: BLE001
            bad = BULK
            c = Client(t)
        with docs.get_lock():
            docs.value += BULK - bad
        with errs.get_lock():
            errs.value += bad


class NodeStats:
    """search-dev's `--stats-file`: the lines since the last read, the merge budget's peaks taken
    over them."""

    def __init__(self, path):
        self.path, self.pos = path, 0

    def read(self):
        try:
            with open(self.path, "rb") as f:
                f.seek(self.pos)
                data = f.read()
        except OSError:
            return {}
        data = data[: data.rfind(b"\n") + 1]
        self.pos += len(data)
        lines = [json.loads(l) for l in data.splitlines() if l.strip()]
        if not lines:
            return {}
        out = dict(lines[-1])
        out["merge"] = {k: max(l["merge"][k] for l in lines) for k in lines[-1]["merge"]}
        out["write_slots_waiting_max"] = max((l.get("write_slots") or {}).get("waiting", 0) for l in lines)
        out["slots_waiting_max"] = max((l.get("slots") or {}).get("waiting", 0) for l in lines)
        return out


def main(out, pid, cg, cpus, node_stats):
    os.makedirs(out, exist_ok=True)
    log = open(os.path.join(out, "samples.jsonl"), "a", buffering=1)
    def emit(kind, **kw):
        kw = {"kind": kind, "t": round(time.time(), 1), "load1": float(open("/proc/loadavg").read().split()[0]), **kw}
        log.write(json.dumps(kw) + "\n")
        print(json.dumps(kw), flush=True)
    admin = {t: Client(t) for t in NAMES}
    for t, c in admin.items():
        c.req("DELETE", f"/{INDEX}")
        st, b = c.req("PUT", f"/{INDEX}", json.dumps(size.MAPPING))
        assert st == 200, (t, st, b)
    sampler = size.Sampler(int(pid), cg, cpus, None)
    sampler.sample()
    node = NodeStats(node_stats)
    docs = {t: mp.Value("q", 0) for t in NAMES}
    errs = {t: mp.Value("q", 0) for t in NAMES}
    stop = mp.Event()
    # Each tenant's clients, and t1's extra ones for the flood.
    gos = {t: mp.Event() for t in NAMES}
    gos["flood"] = mp.Event()
    procs = []
    def spawn(t, n, go, first=0):
        for i in range(first, first + n):
            p = mp.Process(target=worker, args=(t, i, go, stop, docs[t], errs[t]))
            p.start()
            procs.append(p)
    # The probe: a top-10 match on each tenant at PROBE_HZ, tagged with the phase.
    phase = {"name": "setup"}
    probes = []
    probe_stop = threading.Event()
    def probe(t, k):
        c = Client(t, 120)
        nxt = time.time() + k / (PROBE_HZ * TENANTS)
        while not probe_stop.is_set():
            nxt += 1 / PROBE_HZ
            time.sleep(max(0.0, nxt - time.time()))
            ph = phase["name"]
            t0 = time.time()
            st, b = c.req("POST", f"/{INDEX}/_search?request_cache=false", QUERY)
            ms = (time.time() - t0) * 1000
            took = json.loads(b).get("took") if st == 200 else None
            probes.append((ph, t, round(ms, 1), took, st))
    def sample():
        cur = {t: docs[t].value for t in NAMES}
        segs = {}
        for t, c in admin.items():
            st, b = c.req("GET", f"/{INDEX}/_stats/segments,merge,docs,indexing")
            j = json.loads(b)["_all"]["primaries"] if st == 200 else {}
            ix = j.get("indexing", {})
            segs[t] = {"segs": j.get("segments", {}).get("count"), "merges": j.get("merges", {}).get("current"),
                       "throttled": ix.get("is_throttled"), "throttle_ms": ix.get("throttle_time_in_millis")}
        ns = node.read()
        emit("sample", phase=phase["name"], docs=cur, errors={t: errs[t].value for t in NAMES}, shards=segs,
             merge=ns.get("merge"), slots=ns.get("slots"), write_slots=ns.get("write_slots"), cpu_us=ns.get("cpu_us"),
             slots_waiting_max=ns.get("slots_waiting_max"), write_slots_waiting_max=ns.get("write_slots_waiting_max"),
             **sampler.mem(), **sampler.sample())
    def run_phase(name, secs, writers):
        phase["name"] = name
        for t in writers:
            gos[t].set()
        if name == "flood":
            gos["flood"].set()
        t0, start = time.time(), {t: docs[t].value for t in NAMES}
        while time.time() - t0 < secs:
            time.sleep(5)
            sample()
        for t in writers:
            gos[t].clear()
        gos["flood"].clear()
        wall = time.time() - t0
        emit("phase", phase=name, secs=round(wall, 1), docs_s={t: round((docs[t].value - start[t]) / wall) for t in NAMES})
    probers = [threading.Thread(target=probe, args=(t, k), daemon=True) for k, t in enumerate(NAMES)]
    for t in NAMES:
        spawn(t, WORKERS, gos[t])
    spawn("t1", max(0, FLOOD_WORKERS - WORKERS), gos["flood"], WORKERS)
    try:
        [th.start() for th in probers]
        run_phase("all", ALL_S, NAMES)
        for c in admin.values():
            c.req("POST", f"/{INDEX}/_refresh")
        run_phase("idle", IDLE_S, [])
        run_phase("flood", FLOOD_S, ["t1"])
        run_phase("idle_after", IDLE_S, [])
    finally:
        stop.set()
        probe_stop.set()
        for g in gos.values():
            g.set()
        [p.join() for p in procs]
    counts = {}
    for t, c in admin.items():
        c.req("POST", f"/{INDEX}/_refresh")
        st, b = c.req("GET", f"/{INDEX}/_count")
        counts[t] = json.loads(b).get("count")
    emit("final", docs={t: docs[t].value for t in NAMES}, errors={t: errs[t].value for t in NAMES}, count=counts,
         count_ok=all(counts[t] == docs[t].value for t in NAMES))
    with open(os.path.join(out, "probes.jsonl"), "w") as f:
        for p in probes:
            f.write(json.dumps(p) + "\n")
    print(json.dumps(summarize(out)), flush=True)


def summarize(out):
    rows = [json.loads(l) for l in open(os.path.join(out, "samples.jsonl"))]
    probes = [json.loads(l) for l in open(os.path.join(out, "probes.jsonl"))]
    res = {"phases": [r for r in rows if r["kind"] == "phase"], "final": next((r for r in rows if r["kind"] == "final"), None), "probe": {}}
    for ph in ("all", "idle", "flood", "idle_after"):
        for t in NAMES:
            ms = [p[2] for p in probes if p[0] == ph and p[1] == t and p[4] == 200]
            took = [p[3] for p in probes if p[0] == ph and p[1] == t and p[4] == 200]
            bad = sum(1 for p in probes if p[0] == ph and p[1] == t and p[4] != 200)
            if ms:
                res["probe"].setdefault(ph, {})[t] = {"n": len(ms), "bad": bad, "p50": size.pct(ms, 50), "p90": size.pct(ms, 90), "p99": size.pct(ms, 99), "took_p99": size.pct(took, 99)}
    samples = [r for r in rows if r["kind"] == "sample"]
    merges = [r["merge"] for r in samples if r.get("merge")]
    if merges:
        res["merge"] = {"reserved_max": max(m["reserved"] for m in merges), "memory_limit": merges[0]["memory"], "lent_max": max(m["lent"] for m in merges),
                        "merging_max": max(m["merging"] for m in merges), "waiting_max": max(m["waiting"] for m in merges), "pool": merges[0]["pool"], "own": merges[0]["own"]}
    if samples:
        res["anon_max_mib"] = round(max(r["cg_anon"] for r in samples) / (1 << 20))
        res["segs"] = {ph: {t: [min(s["shards"][t]["segs"] or 0 for s in samples if s["phase"] == ph), max(s["shards"][t]["segs"] or 0 for s in samples if s["phase"] == ph)] for t in NAMES}
                       for ph in ("all", "flood") if any(s["phase"] == ph for s in samples)}
        # The indexing throttle: samples that found the tenant's shard throttled, and its
        # `throttle_time_in_millis` at the phase's last sample (it only grows).
        res["throttle"] = {ph: {t: {"samples_throttled": sum(1 for s in samples if s["phase"] == ph and s["shards"][t].get("throttled")),
                                    "ms": max(s["shards"][t].get("throttle_ms") or 0 for s in samples if s["phase"] == ph)} for t in NAMES}
                           for ph in ("all", "flood", "idle_after") if any(s["phase"] == ph for s in samples)}
        res["foreign_cores"] = {ph: round(sum(s.get("foreign_cores_on_server_cpus", 0) for s in samples if s["phase"] == ph) / max(1, sum(1 for s in samples if s["phase"] == ph)), 2) for ph in ("all", "flood")}
        res["own_cores"] = {ph: round(sum(s.get("own_cores", 0) for s in samples if s["phase"] == ph) / max(1, sum(1 for s in samples if s["phase"] == ph)), 2) for ph in ("all", "flood")}
        res["load"] = [samples[0]["load1"], samples[-1]["load1"]]
    with open(os.path.join(out, "summary.json"), "w") as f:
        json.dump(res, f, indent=1)
    return res


if __name__ == "__main__":
    if sys.argv[1] == "summary":
        print(json.dumps(summarize(sys.argv[2]), indent=1))
    else:
        main(*sys.argv[1:])
