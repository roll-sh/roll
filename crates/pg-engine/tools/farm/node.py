#!/usr/bin/env python3
"""One machine of the random test farm: PostgreSQL 18.6 and an engine a shard, without Docker, and shards that never stop.

    node.py run <machine number> <commit> [<kind>]    in front (start it with setsid nohup); kind: checked (default), plain
    node.py status                                    one JSON line: alive, what runs, the counts of the last hour
    node.py stop                                      ends the one that runs, and its servers

Laid out under FARM_DIR (~/farm): pg/ (18.6 with its libraries, bundle.sh makes it), eng/<commit>/<kind>, tools/ (this
directory's parent, or a link to it). Data: FARM_TMP (/tmp/farm). Ports: FARM_PORT (6000) for 18.6 and the next FARM_SHARDS
(5) for the engines. FARM_TURN (240) seconds a turn. FARM_FN (0.6): the share of its queries the first shard runs inside a
function too (random-queries/functions.py; the others take that file's own share). It ends by itself when the disk has less than FARM_MIN_FREE_GB (0) free,
or its data and output pass FARM_MAX_GB (0: no limit). It writes out/finds.jsonl (a line a difference, with the machine, the build and the time) and out/runs.jsonl
(a line a shard's turn: area, seed, seconds, counts). collect.py on the other side fetches and empties both.

18.6 is one server for all shards; every shard has an engine of its own, so what ends a server or stalls it has one
cause. A turn is one area for TURN seconds from a fresh seed. An engine is made anew (an empty data directory) when it
has died, every ENGINE_AGE seconds, and when its memory or data pass a limit.
"""
import collections, json, os, random, re, shutil, signal, subprocess as sp, sys, threading, time

FARM = os.path.realpath(os.environ.get("FARM_DIR") or os.path.expanduser("~/farm"))
TOOLS, OUT, TMP = FARM + "/tools", FARM + "/out", os.environ.get("FARM_TMP", "/tmp/farm")
MIN_FREE_GB, MAX_GB = float(os.environ.get("FARM_MIN_FREE_GB", 0)), float(os.environ.get("FARM_MAX_GB", 0))
PG_PORT, SHARDS = int(os.environ.get("FARM_PORT", 6000)), int(os.environ.get("FARM_SHARDS", 5))
TURN, ENGINE_AGE, MAX_RSS_MB, MAX_DATA_MB = int(os.environ.get("FARM_TURN", 240)), 3600, 2600, 250
# How often an area comes up. (The sets with one answer a build run once, see ONCE.)
AREAS = {"everyday": 14, "classes": 4, "constructs": 5, "dml": 4, "passed": 3, "nested": 3, "equal": 3, "placed": 3, "deep": 4, "outer": 5, "items": 4, "joins": 3, "wide": 4, "ctes": 2, "images": 3, "kept": 4, "counted": 4, "selfjoins": 4, "rings": 3, "owners": 12, "keys": 6,
         "types": 6, "nodes": 5, "ddl": 3, "beside": 4, "rights": 5, "unique": 1,
         "writers": 3, "serializable": 3, "orders": 3, "indexes": 4, "rebuilds": 4, "keptrights": 4, "parsed": 3}
ONCE = ["policies"]  # (On machine 1, or where FARM_ONCE is set.)
ENV = {**os.environ, "ICU_DATA": FARM + "/pg/icu/78.1", "LANG": "C", "PYTHONDONTWRITEBYTECODE": "1", "PATH": FARM + "/pg/bin:" + os.environ["PATH"],
       "RANDOM_QUERIES_PG": str(PG_PORT)}
lock = threading.Lock()


def note(file, **what):
    with lock, open(f"{OUT}/{file}", "a") as f:
        f.write(json.dumps({"t": int(time.time()), "machine": ME, "commit": COMMIT, "kind": KIND, **what}) + "\n")


def up(port):
    r = sp.run([FARM + "/pg/bin/psql", "-X", "-h", "127.0.0.1", "-p", str(port), "-U", "postgres", "-Atc", "SELECT 1"], env={**ENV, "PGCONNECT_TIMEOUT": "10"}, capture_output=True, text=True)
    return r.stdout.strip() == "1"


def wait_up(port, p):
    for _ in range(120):
        if up(port):
            return True
        if p.poll() is not None:
            return False
        time.sleep(.5)
    return False


def end(p, sig=signal.SIGTERM):
    """Ends a process we started, with the group it leads."""
    if p and p.poll() is None:
        for s in (sig, signal.SIGKILL):
            try:
                os.killpg(p.pid, s)
                p.wait(20)
                return
            except (sp.TimeoutExpired, ProcessLookupError):
                pass


def tail(path, n=4000):
    try:
        with open(path, "rb") as f:
            f.seek(max(0, os.path.getsize(path) - n))
            return f.read().decode("utf8", "replace")
    except OSError:
        return ""


def taken(log):
    """Whether a server didn't start because its port is taken: any client's outgoing connection may have it for a while."""
    if not re.search("address( already)? in use", tail(log), re.I):
        return False
    time.sleep(5)
    return True


def megabytes(path):
    n = 0
    for d, _, fs in os.walk(path):
        for f in fs:
            try:
                n += os.stat(f"{d}/{f}").st_blocks * 512
            except OSError:
                pass
    return n >> 20


def room():
    """Why the disk doesn't allow more, or None."""
    v = os.statvfs(TMP)
    free = v.f_bavail * v.f_frsize / 1e9
    if free < MIN_FREE_GB:
        return f"ended: {free:.0f} GB free, under {MIN_FREE_GB:.0f}"
    used = (megabytes(TMP) + megabytes(OUT)) / 1000 if MAX_GB else 0
    if used > MAX_GB:
        return f"ended: {used:.1f} GB of data and output, over {MAX_GB:.0f}"


class Postgres:
    p, read = None, 0

    def log(s):
        return TMP + "/pg.log"

    def crashes(s):
        """18.6's own: a backend that ended by a signal takes every connection with it, and the server goes on. Its log names
        the statement."""
        with open(s.log(), errors="replace") as f:
            f.seek(s.read)
            new = f.read()
            s.read = f.tell()
        for m in re.finditer(r"[^\n]*was terminated by signal[^\n]*(\n[^\n]*DETAIL:[^\n]*(\n\t[^\n]*)*)?", new):
            note("finds.jsonl", bucket="pg-crash", log=m[0][:6000])

    def ensure(s):
        if s.p:
            s.crashes()
        if s.p and s.p.poll() is None:
            return
        if s.p:
            note("finds.jsonl", bucket="pg-died", log=tail(s.log()))
        d = TMP + "/pg"
        shutil.rmtree(d, ignore_errors=True)
        sp.run([FARM + "/pg/bin/initdb", "-D", d, "-U", "postgres", "-A", "trust", "--locale=C", "--encoding=UTF8", "--no-sync"], env=ENV, check=True, stdout=sp.DEVNULL)
        conf = dict(port=PG_PORT, listen_addresses="127.0.0.1", unix_socket_directories="", autovacuum="off", fsync="off", max_wal_size="256MB", dynamic_shared_memory_type="mmap",
                    max_connections=200, max_prepared_transactions=20, logging_collector="off", log_min_messages="log", log_min_error_statement="panic", log_checkpoints="off")
        args = [x for k, v in conf.items() for x in ("-c", f"{k}={v}")]
        for _ in range(60):
            s.read = 0
            s.p = sp.Popen([FARM + "/pg/bin/postgres", "-D", d, *args], env=ENV, stdout=open(s.log(), "w"), stderr=sp.STDOUT, start_new_session=True)
            if wait_up(PG_PORT, s.p):
                return
            if not taken(s.log()):
                break
        raise SystemExit("PostgreSQL doesn't start: " + tail(s.log()))


class Engine:
    p, born = None, 0

    def __init__(s, k):
        s.k, s.port, s.data, s.log = k, PG_PORT + 1 + k, f"{TMP}/en{k}", f"{TMP}/en{k}.log"

    def rss(s):
        try:
            return int(open(f"/proc/{s.p.pid}/statm").read().split()[1]) >> 8
        except (OSError, IndexError, ValueError):
            return 0

    def ensure(s, after=None):
        """A server that answers: the one there, or a new one with an empty directory. `after` is the turn before."""
        if s.p and s.p.poll() is None:
            mem, data = s.rss(), megabytes(s.data)
            if time.time() - s.born < ENGINE_AGE and mem < MAX_RSS_MB and data < MAX_DATA_MB and up(s.port):
                return
            note("runs.jsonl", area="engine", rss=mem, data=data, age=int(time.time() - s.born), after=after)
            if not up(s.port):
                note("finds.jsonl", bucket="hang", area="engine", after=after, log=tail(s.log))
            end(s.p)
        elif s.p:
            note("finds.jsonl", bucket="died", area="engine", rc=s.p.returncode, after=after, log=tail(s.log, 8000))
        for _ in range(60):
            s.start()
            if wait_up(s.port, s.p):
                return
            if not taken(s.log):
                break
        note("finds.jsonl", bucket="died", area="start", log=tail(s.log, 8000))

    def start(s):
        shutil.rmtree(s.data, ignore_errors=True)
        os.makedirs(s.data)
        s.p = sp.Popen([f"{FARM}/eng/{COMMIT}/{KIND}", "--data", s.data, "--listen", f"127.0.0.1:{s.port}", "--no-sync", "--cache-mb", "192", "--plan-cache-mb", "128",
                        "-c", "autovacuum=off", "-c", "max_prepared_transactions=20", "-c", "log_min_error_statement=panic"],
                       env={**ENV, "TMPDIR": s.data, "RUST_BACKTRACE": "1"}, stdout=open(s.log, "w"), stderr=sp.STDOUT, start_new_session=True)
        s.born = time.time()


def command(area, port, seed, secs, out):
    rq, rs = TOOLS + "/random-queries", TOOLS + "/random-sessions"
    py = [sys.executable, "-u"]
    if area in ("joins", "wide"):
        return py + [TOOLS + "/random-joins.py", "--ports", f"{PG_PORT},{port}", f"{seed}-{seed + 999}", "--seconds", str(secs), "--shapes", area, "--n", "150", "--keep", out]
    if area in ("kept", "owners", "keys", "rings"):
        return py + [f"{rq}/{area}.py", str(port), str(seed), str(secs), out]
    if area in ("ddl", "beside", "rights", "keptrights", "parsed", "unique", "writers", "indexes", "rebuilds"):
        return py + [rs + "/run.py", str(port), area, str(seed), str(secs), out]
    if area == "serializable":
        return py + [TOOLS + "/serializable-stress.py", str(port), "--seed", str(seed), "--seconds", str(secs), "--sessions", "6", "--farm", out]
    if area == "orders":
        return py + [TOOLS + "/random-serializable.py", "--port", str(port), "--reference", str(PG_PORT), "--seed", str(seed), "--seconds", str(secs), "--farm", out]
    if area == "policies":
        return py + [rs + "/policies.py", str(port), out]
    return py + [rq + "/run.py", str(port), area, str(seed), str(secs), out]


stopping = threading.Event()


def shard(k, once):
    eng, r, after, n = Engine(k), random.Random(f"{ME}-{k}-{time.time()}"), None, 0
    bag = [a for a, w in AREAS.items() for _ in range(w) if os.path.exists(command(a, 0, 0, 0, "")[2])]
    now[k] = None
    try:
        while not stopping.is_set():
            try:
                eng.ensure(after)
                area = once.pop() if once else r.choice(bag)
            except IndexError:
                continue
            # A seed is nobody else's: the machine, the shard and the second are in it (a turn takes less than one a second).
            seed = (ME * 10 + k) * 1_000_000_000 + int(time.time()) % 1_000_000_000
            out, log = f"{TMP}/turn{k}.jsonl", f"{TMP}/turn{k}.log"
            open(out, "w").close()
            t0 = time.time()
            env = ENV if k else {**ENV, "RANDOM_QUERIES_FN": os.environ.get("FARM_FN", ".6")}
            p = sp.Popen(command(area, eng.port, seed, TURN, out), env=env, stdout=open(log, "w"), stderr=sp.STDOUT, start_new_session=True, cwd=TMP)
            now[k] = (area, seed, int(t0), p)
            limit = t0 + (TURN + 150 if area not in ONCE else 3600)
            last, asleep = time.time(), 0
            while p.poll() is None and time.time() < limit and not stopping.is_set():
                time.sleep(1)
                if time.time() - last > 60:  # (The machine was asleep: a cloud machine nobody talks to is stopped for a while.)
                    asleep += time.time() - last
                    limit += time.time() - last
                last = time.time()
            late = p.poll() is None and not stopping.is_set()
            if late:
                q = sp.run([FARM + "/pg/bin/psql", "-X", "-h", "127.0.0.1", "-p", str(eng.port), "-U", "postgres", "-Atc", "SELECT pid, state, wait_event_type, wait_event, now() - query_start, left(query, 3000) FROM pg_stat_activity WHERE state <> 'idle'"],
                           env={**ENV, "PGCONNECT_TIMEOUT": "10"}, capture_output=True, text=True, timeout=60).stdout
                note("finds.jsonl", bucket="hang", area=area, seed=seed, shard=k, activity=q[:8000], log=tail(log))
            end(p, signal.SIGKILL)
            text = tail(log, 20000).strip()
            try:
                counts = json.loads(text.splitlines()[-1])
            except (ValueError, IndexError):
                counts = {}
                if not late and not stopping.is_set():
                    note("finds.jsonl", bucket="broke", area=area, seed=seed, shard=k, rc=p.returncode, log=text[-3000:])
            # A turn that compared next to nothing finds nothing: that must be seen. (unique, writers, serializable and orders have no 18.6 beside them.)
            c = counts.get("counts") or {}
            asked, full = c.get("queries", 0) + c.get("pg-gone", 0), c.get("compared", 0 if area not in ("unique", "writers", "serializable", "orders", "indexes", "rebuilds", "rings") else c.get("queries", 0))
            short = bool(counts) and not stopping.is_set() and (not full or 2 * full < asked or "dead" in c)
            if short:
                note("finds.jsonl", bucket="broke", area=area, seed=seed, shard=k, what="a turn that compared less than half of its queries", log=f"{full} of {asked}: {json.dumps(c)}\n{text[-2000:]}")
            for l in open(out, errors="replace"):
                try:
                    d = json.loads(l)
                except ValueError:
                    continue
                note("finds.jsonl", **{"area": area, "seed": seed, **d, "shard": k}, **({"asleep": round(asleep)} if asleep else {}))
            if area in ONCE and counts:
                open(f"{FARM}/{area}-{COMMIT}", "w").close()
            after = dict(area=area, seed=seed)
            note("runs.jsonl", area=area, seed=seed, shard=k, secs=round(time.time() - t0 - asleep), rss=eng.rss(), **({"short": True} if short else {}), **{x: counts[x] for x in ("counts", "tags", "next") if x in counts})
            n += 1
    except Exception as e:  # (A shard that ends must be seen.)
        note("finds.jsonl", bucket="broke", area="node", shard=k, log=repr(e))
        raise
    finally:
        if now.get(k):
            end(now[k][3], signal.SIGKILL)
        end(eng.p)


now = {}


def main():
    global ME, COMMIT, KIND
    cmd = sys.argv[1] if len(sys.argv) > 1 else ""
    pidfile = FARM + "/node.pid"
    try:
        pid = int(open(pidfile).read())
        alive = "node.py" in open(f"/proc/{pid}/cmdline").read()
    except (OSError, ValueError):
        pid, alive = 0, False
    if cmd == "stop":
        if alive:
            os.kill(pid, signal.SIGTERM)
            for _ in range(60):
                if not os.path.exists(f"/proc/{pid}"):
                    break
                time.sleep(.5)
        print("stopped" if alive else "wasn't running")
    elif cmd == "status":
        t, by, q, size = time.time(), collections.Counter(), 0, lambda f: os.path.getsize(f) if os.path.exists(f) else 0
        for l in open(OUT + "/runs.jsonl") if os.path.exists(OUT + "/runs.jsonl") else ():
            d = json.loads(l)
            if d["t"] > t - 3600 and "counts" in d:
                by[d["area"]] += d["counts"].get("queries", 0)
        print(json.dumps(dict(alive=alive, up=int(t - os.stat(pidfile).st_mtime) if alive else 0, hour=dict(by), queries=sum(by.values()), finds=size(OUT + "/finds.jsonl"),
                              now=open(FARM + "/now").read().split("\n") if alive and os.path.exists(FARM + "/now") else [], load=open("/proc/loadavg").read().split()[0],
                              free_mb=int(next(l for l in open("/proc/meminfo") if l.startswith("MemAvailable")).split()[1]) >> 10, tmp_mb=megabytes(TMP))))
    elif cmd == "run" and len(sys.argv) >= 4:
        if alive:
            sys.exit(f"runs already, pid {pid}")
        ME, COMMIT, KIND = int(sys.argv[2]), sys.argv[3], sys.argv[4] if len(sys.argv) > 4 else "checked"
        os.makedirs(OUT, exist_ok=True)
        shutil.rmtree(TMP, ignore_errors=True)
        os.makedirs(TMP)
        if room():
            sys.exit(room())
        open(pidfile, "w").write(str(os.getpid()))
        signal.signal(signal.SIGTERM, lambda *_: stopping.set())
        pg = Postgres()
        pg.ensure()
        once = [a for a in ONCE if (ME == 1 or os.environ.get("FARM_ONCE")) and not os.path.exists(f"{FARM}/{a}-{COMMIT}") and os.path.exists(command(a, 0, 0, 0, "")[2])]
        ts = [threading.Thread(target=shard, args=(k, once)) for k in range(SHARDS)]
        for t in ts:
            t.start()
        while not stopping.is_set():
            pg.ensure()
            with open(FARM + "/now", "w") as f:
                f.write("\n".join(f"{k} {v[0]} {v[1]} {int(time.time() - v[2])}s" for k, v in sorted(now.items()) if v))
            full = room()
            if full:
                note("runs.jsonl", area="node", ended=full)
                print(full, flush=True)
                stopping.set()
            stopping.wait(10)
        for t in ts:
            t.join()
        end(pg.p, signal.SIGINT)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
