#!/usr/bin/env python3
"""scripts/check-sqlite-worker.py IMAGE [--without-root]: one node of roll sqlite in the fleet's image, as the fleet runs it (its own user,
Docker's default seccomp profile, no capability added), and what the kernel says of the process that runs a tenant's SQL.

A database is made, written, read, left alone until its process ends, and woken. Then rolld gets SIGKILL and no worker may be
left. It reads a worker's /proc from the host, partly as root (`sudo -n`): a worker isn't dumpable, so nobody else can. `--without-root` leaves
that part out, and says so.
Exits 1 when something isn't as it must be."""
import json, os, re, subprocess, sys, time, urllib.error, urllib.request

IMAGE, NAME = sys.argv[1], "roll-sqlite-worker-check"
TOKEN = "roll-sqlite-worker-check-operator-token-0123456789"
ROOT = "--without-root" not in sys.argv
bad = []


def docker(*a, ok=True):
    r = subprocess.run(["docker", *a], capture_output=True, text=True)
    if ok and r.returncode:
        sys.exit(f"docker {' '.join(a)}: {r.stderr.strip()}")
    return r.stdout.strip()


def ask(url, token, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(url, data, {"authorization": f"Bearer {token}", "content-type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return r.status, json.loads(r.read())
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()[:300]


def must(what, right, saw):
    print(f"{'ok ' if right else 'BAD'} {what}: {saw}", flush=True)
    if not right:
        bad.append(what)


def read(path):
    try:
        return open(path, errors="replace").read()
    except OSError:
        return ""


def as_root(*a):
    if not ROOT:
        return None
    r = subprocess.run(["sudo", "-n", *a], capture_output=True, text=True, errors="replace")
    if r.returncode:
        sys.exit(f"sudo -n {' '.join(a)}: {r.stderr.strip()} (--without-root leaves this part out)")
    return r.stdout


def status(pid):
    return dict(l.split(":\t", 1) for l in read(f"/proc/{pid}/status").splitlines() if ":\t" in l)


def below(pid):
    """Every process under `pid`."""
    parents = {}
    for p in filter(str.isdigit, os.listdir("/proc")):
        parents.setdefault(status(p).get("PPid", "").strip(), []).append(p)
    out, todo = [], [str(pid)]
    while todo:
        kids = parents.get(todo.pop(), [])
        out += kids
        todo += kids
    return out


def named(pids, name):
    return [p for p in pids if read(f"/proc/{p}/cmdline").split("\0")[0].endswith(name)]


def workers(init):
    """(those that only start others, those that run SQL)"""
    all_ = named(below(init), "roll-sqlite-workers")
    many = [p for p in all_ if int(status(p).get("Threads", "0")) > 1]
    return [p for p in all_ if p not in many], many


def wait(what, within, f):
    start = time.time()
    while not (got := f()):
        if time.time() - start > within:
            must(what, False, f"not within {within} s")
            return None, within
        time.sleep(0.1)
    return got, time.time() - start


def main():
    print("the kernel:", os.uname().release, os.uname().machine, "| Docker:", docker("version", "-f", "{{.Server.Version}}"),
          "|", docker("info", "-f", "{{.SecurityOptions}}"), flush=True)
    env = {"ROLL_PRODUCTS": "sqlite", "ROLL_ADMIN_TOKEN": TOKEN, "ROLL_API": "0.0.0.0:7070", "ROLL_SQLITE": "0.0.0.0:7071",
           "ROLL_SQLITE_CACHE_MB": "256", "ROLL_DATABASES_ON_SMALL_NODES": "true", "ROLL_CLUSTER_BACKEND": "memory"}
    # Under a shell that stays: rolld alone under tini would take the container with it, and its workers.
    docker("run", "-d", "--name", NAME, "-p", "127.0.0.1::7070", "-p", "127.0.0.1::7071", *[x for k, v in env.items() for x in ("-e", f"{k}={v}")],
           IMAGE, "bash", "-c", "rolld & wait; sleep infinity")
    api, sql = (f"http://{docker('port', NAME, p).splitlines()[0]}" for p in ("7070", "7071"))
    init = docker("inspect", "-f", "{{.State.Pid}}", NAME)

    def up():
        try:
            return ask(f"{api}/v1/sqlite", TOKEN)[0] == 200
        except OSError:
            return False
    if not wait("rolld answers", 120, up)[0]:
        print(docker("logs", "--tail", "40", NAME))
        return
    said, db = ask(f"{api}/v1/sqlite/databases", TOKEN, {"name": "check"})
    must("a database is made", said == 201, said if said == 201 else db)
    if said != 201:
        print(docker("logs", "--tail", "40", NAME))
        return
    token = db["auth"]["token"]

    def query(q):
        return ask(f"{sql}/query", token, {"sql": q})
    for q in ("CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT)", "INSERT INTO t VALUES (1, 'kept'), (2, 'too')"):
        said, r = query(q)
        must(q.split(" ")[0], said == 200, said if said == 200 else r)
    rows = lambda: (lambda s, r: r["results"][0]["rows"] if s == 200 else (s, r))(*query("SELECT id, v FROM t ORDER BY id"))
    want = [[1, "kept"], [2, "too"]]
    got = rows()
    must("it is read back", got == want, got)

    rolld = named(below(init), "rolld")[0]
    nursery, many = workers(init)
    must("one process runs the SQL, one starts such processes", (len(nursery), len(many)) == (1, 1), f"{len(many)}, {len(nursery)}")
    if many and nursery:
        w, s, n = many[0], status(many[0]), status(nursery[0])
        print("   threads:", s["Threads"].strip(), "| memory:", s.get("VmRSS", "?").strip())
        must("its user, four times", s["Uid"].split() == ["10001"] * 4, s["Uid"].split())
        must("capabilities (effective, permitted, inheritable, ambient)", all(int(s[c], 16) == 0 for c in ("CapEff", "CapPrm", "CapInh", "CapAmb")), s["CapEff"].strip())
        must("no new privileges", s["NoNewPrivs"].strip() == "1", s["NoNewPrivs"].strip())
        must("a filter of its own beside Docker's", (s["Seccomp"].strip(), s["Seccomp_filters"].strip()) == ("2", "2"), f"mode {s['Seccomp'].strip()}, {s['Seccomp_filters'].strip()} filters")
        # The filter goes on for all threads at once, and none can be made after it: so it's on every one of them.
        each = [(t["NoNewPrivs"].strip(), t["Seccomp"].strip(), t["Seccomp_filters"].strip()) for t in (status(f"{w}/task/{n}") for n in os.listdir(f"/proc/{w}/task"))]
        must("each of its threads the same", len(each) == int(s["Threads"]) and set(each) == {("1", "2", "2")}, f"{len(each)} threads, {set(each)}")
        must("the one that starts it has Docker's only", n["Seccomp_filters"].strip() == "1", n["Seccomp_filters"].strip())
        limits = {m[1].strip(): m[2] for m in re.finditer(r"^(Max [a-z ]+?)\s{2,}(\S+)", read(f"/proc/{w}/limits"), re.M)}
        saw = {k: limits.get(k) for k in ("Max open files", "Max file size", "Max core file size")}
        must("its limits", list(saw.values()) == ["256", "0", "0"], saw)
        must("the kernel ends it before rolld", read(f"/proc/{w}/oom_score_adj").strip() == "1000", read(f"/proc/{w}/oom_score_adj").strip())
        files = as_root("find", f"/proc/{w}/fd", "-type", "l", "-printf", "%f %l\\n")
        if files is None:
            print("??? its open files and environment: NOT LOOKED AT")
        else:
            # Its output and errors go nowhere (process.rs starts it so), and what else it has are sockets: to rolld, and one a connection.
            files = dict(l.split(" ", 1) for l in files.splitlines())
            odd = {n: f for n, f in files.items() if not f.startswith("socket:") and not (n in ("1", "2") and f == "/dev/null")}
            must("open: sockets, and /dev/null as 1 and 2", files and not odd, odd or {n: f.split(":")[0] for n, f in files.items()})
            names = [e.split("=")[0] for e in as_root("cat", f"/proc/{w}/environ").split("\0") if e]
            must("its environment holds nothing", not set(names) - {"TZ", "ROLL_SQLITE_WORKER", "MIMALLOC_ARENA_EAGER_COMMIT"}, names)

    gone, took = wait("left alone, its process ends", 60, lambda: not workers(init)[1])
    if gone:
        must("left alone, its process ends", True, f"{took:.1f} s after the last request")
    gone, took = wait("left alone, no process of it is left", 60, lambda: not any(workers(init)))
    if gone:
        must("left alone, no process of it is left", True, f"{took:.1f} s later")
    start = time.time()
    got = rows()
    must("woken, it has what was written", got == want, f"{(time.time() - start) * 1000:.0f} ms, {got}")

    must("there is one to lose", len(workers(init)[1]) == 1, len(workers(init)[1]))
    if ROOT:
        as_root("kill", "-KILL", rolld)
    else:
        docker("exec", NAME, "bash", "-c", "kill -KILL $(pidof rolld)")
    gone, took = wait("rolld killed: no worker is left", 1, lambda: not any(workers(init)))
    if gone:
        must("rolld killed: no worker is left", True, f"{took:.1f} s")
    must("the container still runs, so that says something", docker("inspect", "-f", "{{.State.Running}}", NAME) == "true", "running")


docker("rm", "-fv", NAME, ok=False)
try:
    main()
finally:
    docker("rm", "-fv", NAME, ok=False)
print(f"\n{'RED: ' + ', '.join(bad) if bad else 'all as it must be' if ROOT else 'as it must be, but for its open files and environment'}")
sys.exit(1 if bad else 0)
