#!/usr/bin/env python3
"""Repeats the farm's differences alone, and makes them small.

    judge.py <commit> <finds.jsonl> <verdicts.jsonl> <seconds in all> [<seconds a find>] [<workers>]

On a machine that runs no shards: 18.6 and, a worker, the checked and the plain engine. Every find becomes a script that
stands alone (tables, settings, messages), is run on all three, and is then cut while 18.6 and the engine still differ in
the same way. A line a find: the find's `key` (its place in the file), `again` (which builds still differ; none: it was the
load), `ddl`, `msgs`, both answers, both plans. Finds not reached in time are left out. What takes too long (`slow`,
`hang`) is run by itself after the others. An entry of found.md (collect.py again) is only run, not cut. FARM_DIR as for node.py; JUDGE_TMP (/tmp/judge) for data, JUDGE_PORT (6100) and the
2 x <workers> ports after it.
"""
import json, os, random, re, sys, threading, time

TOOLS = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.dont_write_bytecode = True
PG = int(os.environ.get("JUDGE_PORT", 6100))
os.environ["RANDOM_QUERIES_PG"] = str(PG)
sys.path[:0] = [TOOLS + "/random-queries", TOOLS + "/farm"]
import importlib.util
import gen, kept, node, run, shrink
from gen import Query, quote
from pgc import Conn, Gone

JUDGE = os.environ.get("JUDGE_TMP", "/tmp/judge")
LIMIT = 10  # Seconds a statement may take here; `slow` is past SLOW of them and past 10 times 18.6's.
SLOW = 2.5


def module(name, path):
    s = importlib.util.spec_from_file_location(name, path)
    m = importlib.util.module_from_spec(s)
    s.loader.exec_module(m)
    return m


joins = module("random_joins", TOOLS + "/random-joins.py")


TOKEN = re.compile(r"'(?:[^']|'')*'|\"[^\"]*\"|\$(\w*)\$.*?\$\1\$|;|[^'\";$]+|.", re.S)


def statements(text):
    """A script's statements, as psql sends them."""
    out, now = [], ""
    for m in TOKEN.finditer(text):
        if m[0] == ";":
            out.append(now.strip())
            now = ""
        else:
            now += m[0]
    return [x for x in out + [now.strip()] if x]


def case(d):
    """(ddl, messages, whether a message changes the database for good); a message is a text, or [text, parameters]."""
    a = d["area"]
    if a in ("joins", "wide"):
        ddl = joins.schema() + (joins.wide_schema() if a == "wide" else [])
        sql, _, bind = d["sql"].rstrip(";").partition(" \\bind ")
        last = [[sql, bind.rsplit(" \\g", 1)[0].split()]] if bind else statements(sql)
        return [q.rstrip(";") for q in ddl], [d["settings"].rstrip(";"), *last], False
    if a == "policies":
        # (Its tables are in a schema of their own, and a script begins with RESET ALL.)
        return d["ddl"], [q for q in d["ddl"] if q.startswith("SET search_path")] + d["history"], False
    if a in ("owners", "keys"):
        return d["ddl"], d["history"], True
    if a == "kept":
        # The tables carry what the seed's sessions before this one did, and the server's plans are as old as they are.
        r, msgs = random.Random(f"kept-{d['seed']}"), []
        ddl = kept.schema(r)
        for _ in range(d["i"]):
            msgs += kept.session(r)[1] + ["RESET ALL; DEALLOCATE ALL"]
        return ddl, msgs + d["history"], True
    sc = run.KINDS.get(a, gen).Schema(random.Random(f"{a}-{d['seed']}"))
    ddl = [f"SET timezone = '{sc.tz}'"] + sc.ddl()
    q = Query(d["raw"], d["params"], set(), d["ordered"], d["dml"])
    ks = [d["which"]] if d["step"] == 0 else [1 - d["which"], d["which"], 1 - d["which"], d["which"]] if q.params else [0] * (d["step"] + 1)
    st, mode = d["settings"].split("; SET plan_cache_mode")[0], d["mode"]
    if q.dml:
        return ddl, [st, "BEGIN", q.render(ks[-1]), q.dml, "ROLLBACK"], False
    if mode == "simple":
        return ddl, [st] + [q.render(k) for k in ks], False
    text, used = q.prepared()
    if mode == "ext":
        return ddl, [st] + [[text, [q.params[i][1][k] for i in used]] for k in ks], False
    if mode.startswith("cursor"):
        n = mode.split()[1]
        return ddl, [st, "BEGIN", f"DECLARE c {'SCROLL ' if 'scroll' in mode else ''}CURSOR FOR {q.render(ks[-1])}", f"FETCH {n} FROM c"] + (["MOVE BACKWARD ALL FROM c"] if "scroll" in mode else []) + ["FETCH ALL FROM c", "ROLLBACK"], False
    ex = lambda k: "EXECUTE s1" + (" (" + ", ".join(quote(q.params[i][1][k]) for i in used) + ")" if used else "")
    return ddl, [f"{st}; SET plan_cache_mode = {mode}", f"PREPARE s1 AS {text}"] + [ex(k) for k in ks], False


class Side:
    def __init__(s, port, db):
        s.port, s.db, s.c, s.ddl = port, db, None, None

    def admin(s, q):
        for _ in range(120):
            try:
                a = Conn(s.port, timeout=60)
                r = a.simple(q)
                a.close()
                return r
            except (Gone, OSError):
                time.sleep(.5)  # (The server is being started again.)
        raise RuntimeError(f"port {s.port} doesn't answer")

    def make(s, ddl):
        if s.c:
            s.c.close()
        for _ in range(60):
            s.admin(f"DROP DATABASE IF EXISTS {s.db} WITH (FORCE)")
            r = s.admin(f"CREATE DATABASE {s.db}")
            if not r[-1][2]:
                break
            time.sleep(2)  # (A query that can't be stopped, from the case before, still has the old one.)
        else:
            raise RuntimeError(f"no fresh database on port {s.port}: {r[-1]}")
        s.c, s.ddl = None, None
        errors = [s.ask(q)[0] for q in ddl]
        s.ddl = ddl
        return errors

    def ask(s, m):
        """(sqlstate or None, rows, message, seconds)"""
        t = time.time()
        try:
            if not s.c:
                s.c = Conn(s.port, s.db, timeout=LIMIT + 20)
                s.c.simple(f"SET statement_timeout = {LIMIT * 1000}")
            r = run.answer(s.c.simple(m) if isinstance(m, str) else s.c.ext(m[0], m[1], "x" + str(abs(hash(m[0])))))
        except (Gone, OSError) as e:
            s.c = None
            r = "GONE", [], str(e)
        return (*r, time.time() - t)

    def script(s, ddl, msgs, changes, extra=None):
        """The answer of every message, put together; the time is the longest one's."""
        if s.ddl != ddl or changes:
            s.make(ddl)
        elif s.c:
            s.ask("ROLLBACK")
            s.ask("RESET ALL; DEALLOCATE ALL; CLOSE ALL")
            if s.c:
                s.c.named.clear()
        s.ask(f"SET statement_timeout = {LIMIT * 1000}")
        rows, longest = [], 0
        for i, m in enumerate(msgs):
            if extra and i == len(msgs) - 1:
                s.ask(extra)
            r = s.ask(m)
            longest = max(longest, r[3])
            if isinstance(m, str) and m.startswith("RESET ALL"):
                s.ask(f"SET statement_timeout = {LIMIT * 1000}")
            if r[0] and changes and i < len(msgs) - 1 and r[0] != "GONE":
                continue  # (A session goes on after an error.)
            if r[0]:
                return r[0], [], r[2], longest
            rows = r[1] if m not in ("ROLLBACK", "COMMIT") else rows
        return None, rows, "", longest


def plain_text(m):
    """An error's text without names and numbers."""
    return re.sub(r"\s+", " ", re.sub(r"\"[^\"]*\"|'[^']*'|\d+", "_", m.split("\n")[0]))[:160]


def differ(want, got, ordered):
    """The bucket and, for an error, what kind: two scripts with one of these have one difference."""
    if got[0] == "GONE":
        return "crash", ""
    if want[0] == "57014":
        return None
    if got[0] == "57014" or got[3] > SLOW and got[3] > 10 * want[3]:
        return "slow", ""
    b = run.judge(want, got, ordered)
    if not b or b == "repr":
        return None
    return (b, f"{want[0]} {plain_text(want[2])} / {got[0]} {plain_text(got[2])}") if b == "error" else (b, "")


class Small:
    """One find on 18.6 and one engine, cut down."""

    def __init__(s, pg, en, d, end):
        s.pg, s.en, s.end, s.ordered, s.tries = pg, en, end, d["ordered"], 0
        s.ddl, s.msgs, s.changes = case(d)
        s.kind = None

    def bad(s, ddl=None, msgs=None, sure=False):
        ddl, msgs = s.ddl if ddl is None else ddl, s.msgs if msgs is None else msgs
        s.tries += 1
        want = s.pg.script(ddl, msgs, s.changes)
        got = s.en.script(ddl, msgs, s.changes)
        k = differ(want, got, s.ordered)
        if not k or s.kind and k != s.kind:
            return None
        # A statement that is cut to one 18.6 refuses is no smaller case, unless that was the find.
        if want[0] and not (s.kind and s.kind[0] == "error"):
            if s.kind or k[0] != "error":
                return None
        if k[0] in ("rows", "order") and not s.changes:
            for ps in run.PGSETS:
                o = s.pg.script(ddl, msgs, False, "RESET ALL; " + ps)
                if o[0] != "57014" and run.judge(want, o, s.ordered) not in (None, "repr"):
                    return None
        s.want, s.got = want, got
        return k

    def late(s):
        return time.time() > s.end

    def fewer(s, items, test):
        """`items` with as many left out as `test` allows (halves, quarters, .. single ones)."""
        size = max(1, len(items) // 2)
        while items and not s.late():
            i, hit = 0, False
            while i < len(items) and not s.late():
                new = items[:i] + items[i + size:]
                if test(new):
                    items, hit = new, True
                else:
                    i += size
            if size == 1 and not hit:
                break
            size = max(1, size // 2)
        return items

    def message(s, k):
        """Message k with fewer tokens."""
        m = s.msgs[k]
        ts = shrink.toks(m if isinstance(m, str) else m[0])
        put = lambda ts: s.msgs[:k] + [shrink.join(ts) if isinstance(m, str) else [shrink.join(ts), m[1]]] + s.msgs[k + 1:]
        changed = True
        while changed and not s.late():
            changed, spans = False, []

            def walk(a, b):
                u = [(a + x, a + y) for x, y in shrink.units(ts[a:b])]
                for size in (32, 16, 12, 8, 7, 6, 5, 4, 3, 2, 1):
                    spans.extend((u[i][0], u[i + size - 1][1]) for i in range(len(u) - size + 1))
                for x, y in u:
                    if y - x > 2:
                        spans.append((x, x + 1, y - 1, y))  # The brackets alone.
                        walk(x + 1, y - 1)

            walk(0, len(ts))
            spans.sort(key=lambda z: z[0] - z[-1])
            i = 0
            while i < len(spans) and not s.late():
                z = spans[i]
                i += 1
                new = ts[:z[0]] + ts[z[1]:] if len(z) == 2 else ts[:z[0]] + ts[z[1]:z[2]] + ts[z[3]:]
                # (An order that goes while its LIMIT stays leaves rows that no one is sure of.)
                if not new or s.ordered and new.count("ORDER") < ts.count("ORDER") or "LIMIT" in new and ts.count("ORDER") != new.count("ORDER"):
                    continue
                if s.bad(msgs=put(new)):
                    ts, changed = new, True
                    s.msgs = put(new)
                    break

    def rows(s):
        """Every INSERT .. VALUES of the tables with fewer rows, every generate_series shorter."""
        for k, q in enumerate(s.ddl):
            put = lambda x: s.ddl[:k] + [x] + s.ddl[k + 1:]
            if m := re.match(r"(INSERT INTO [^;]*? VALUES )(\(.*\))$", q, re.S):
                ts = shrink.toks(m[2])
                rs = [shrink.join(ts[a:b]) for a, b in shrink.units(ts) if ts[a] == "("]
                rs = s.fewer(rs, lambda x: x and s.bad(ddl=put(m[1] + ", ".join(x))))
                s.ddl = put(m[1] + ", ".join(rs)) if s.bad(ddl=put(m[1] + ", ".join(rs))) else s.ddl
            elif m := re.search(r"generate_series\(1, ?(\d+)\)", q):
                n = int(m[1])
                while n > 1 and not s.late() and s.bad(ddl=put(q.replace(m[0], f"generate_series(1, {n // 2})"))):
                    n //= 2
                    s.ddl = put(q.replace(m[0], f"generate_series(1, {n})"))

    def run(s):
        s.kind = s.bad() or s.bad()
        if not s.kind:
            return False
        if s.kind[0] == "slow":
            return True  # (Smaller is faster: the case stays as it is.)
        head = s.msgs[0]
        if not s.changes and isinstance(head, str) and head.startswith("RESET ALL"):
            for lone in ([m for m in s.msgs[-1:] if isinstance(m, str) and not m.startswith("EXECUTE")] or [None]):
                if lone and len(s.msgs) > 2 and s.bad(msgs=[head, lone]):
                    s.msgs = [head, lone]
            sets = [x for x in s.msgs[0].split("; ") if not x.startswith("RESET ALL") and "statement_timeout" not in x]
            put = lambda x: ["; ".join(["RESET ALL", *x])] + s.msgs[1:]
            if s.bad(msgs=put(sets)):
                s.msgs = put(s.fewer(sets, lambda x: s.bad(msgs=put(x))))
        s.msgs = s.fewer(s.msgs, lambda x: x and s.bad(msgs=x))
        # The statement first, while the tables stay: a try with other tables makes the databases again.
        words = lambda: [s.message(k) for k in reversed(range(len(s.msgs))) if not (isinstance(s.msgs[k], str) and s.msgs[k].startswith("RESET ALL"))]
        if not s.changes:
            words()
        s.ddl = s.fewer(s.ddl, lambda x: s.bad(ddl=x))
        if s.changes:
            words()
        s.rows()
        for k in reversed(range(len(s.msgs))):
            s.message(k)
        return True


def explain(side, small):
    """The plan of the last message that has one, under the messages before it."""
    ms = [i for i, m in enumerate(small.msgs) if re.match(r"\s*(SELECT|WITH|VALUES|UPDATE|DELETE|INSERT|MERGE|EXECUTE|\()", m if isinstance(m, str) else m[0])]
    if not ms:
        return []
    m = small.msgs[ms[-1]]
    if not isinstance(m, str):
        q, vals = m
        for k in range(len(vals), 0, -1):
            q = q.replace(f"${k}", quote(vals[k - 1]) if vals[k - 1] is not None else "NULL")
        m = q
    r = side.script(small.ddl, small.msgs[:ms[-1]] + ["EXPLAIN (COSTS off) " + m], small.changes)
    return [str(x[0]) for x in r[1][:60]] if not r[0] else [f"{r[0]} {r[2][:200]}"]


def sessions(d, port, plain, end):
    """A schedule of random-sessions/run.py again, with fewer steps."""
    rs = module("sessions_run", TOOLS + "/random-sessions/run.py")
    tag, tried = f"j{port}", 0
    for p in (PG, port, plain):
        rs.base(p, tag)
    v = rs.verdict(*rs.both(port, tag, d["sessions"], d["order"]))
    if not v[0] or v[0] == "oracle":
        return None
    kind, best = v[0], None

    def what(v):
        """The difference itself: a smaller schedule with another one is another find."""
        return (v[0], *(plain_text(x[0][2]) if x else "" for x in v[1][1:3])) if v[0] == "diverge" else (v[0],)

    first = what(v)

    def go(steps, on=port):
        nonlocal tried
        tried += 1
        k = max(i for i, _ in steps) + 1
        # (Where an answer differs, the state after it isn't looked at: that takes longer than all the rest.)
        pg, en = rs.both(on, tag, [[q for i, q in steps if i == j] for j in range(k)], [i for i, _ in steps], kind in ("damage", "state"))
        return rs.verdict(pg, en), pg, en

    def test(x):
        nonlocal best
        if not x or time.time() > end:
            return False
        r = go(x)
        if r[0][0] and what(r[0]) == first:
            best = r
            return True
        return False

    # The order the statements were sent in, instead of the random turns.
    left, steps = [list(p) for p in d["sessions"]], []
    for i in d["order"] + list(range(len(left))) * 60:
        if left[i]:
            steps.append((i, left[i].pop(0)))
    if not test(steps):
        return dict(kind=[kind, ""], where=v[1], ddl=[], msgs=[f"s{i}: {q}" for i, q in steps], want=[], got=[], again=["checked"], tries=tried)
    if kind == "diverge":
        lo, hi = 0, len(steps)  # (The first `hi` steps show it, the first `lo` don't.)
        while hi - lo > 1 and time.time() < end:
            mid = (lo + hi) // 2
            if test(steps[:mid]):
                hi = mid
            else:
                lo = mid
        steps = steps[:hi]
    size, again = max(1, len(steps) // 2), ["checked"]
    while time.time() < end:
        i, hit = 0, False
        while i < len(steps) and time.time() < end:
            if test(new := steps[:i] + steps[i + size:]):
                steps, hit = new, True
            else:
                i += size
        if size == 1 and not hit:
            break
        size = max(1, size // 2)
    (v, pg, en) = best
    if (r := go(steps, plain)[0])[0] and what(r) == first:
        again.append("plain")
    return dict(kind=[kind, ""], where=v[1], ddl=[], msgs=[f"s{i}: {q}" for i, q in steps], want=pg[0][-30:], got=en[0][-30:], again=again, tries=tried)


def still(d, w, builds):
    """Which builds still show an entry of found.md (collect.py again): its small case once more, twice where it's gone."""
    if "sessions" in d:
        rs = module("sessions_run", TOOLS + "/random-sessions/run.py")
        ports, tag = {b: p for b, p in builds.items()}, f"j{w}a"
        for p in (PG, *ports.values()):
            rs.base(p, tag)
        test = lambda b: rs.verdict(*rs.both(ports[b], tag, d["sessions"], d["order"], d["bucket"] in ("damage", "state")))[0] not in (None, "", "oracle")
        return dict(again=[b for b in builds if test(b) or test(b)])
    pg, again = Side(PG, f"j{w}"), []
    try:
        for b, port in builds.items():
            en = Side(port, f"j{w}")
            try:
                test = lambda: differ(pg.script(d["ddl"], d["msgs"], d["changes"]), en.script(d["ddl"], d["msgs"], d["changes"]), d["ordered"])
                if test() or test():
                    again.append(b)
            finally:
                en.c and en.c.close()
                en.admin(f"DROP DATABASE IF EXISTS {en.db} WITH (FORCE)")
        return dict(again=again)
    finally:
        pg.c and pg.c.close()
        pg.admin(f"DROP DATABASE IF EXISTS {pg.db} WITH (FORCE)")


def one(d, w, end):
    a, builds = d["area"], {"checked": node.PG_PORT + 1 + 2 * w, "plain": node.PG_PORT + 2 + 2 * w}
    if "entry" in d:
        return still(d, w, builds)
    if d["bucket"] in ("died", "hang", "broke", "pg-died") and "sessions" not in d:
        return dict(again=None)
    if "sessions" in d:
        return sessions(d, builds["checked"], builds["plain"], end) or dict(again=[])
    if a in ("unique", "writers", "serializable", "orders") or d["bucket"] == "ddl":
        return dict(again=None)
    pg, sides, again, first = Side(PG, f"j{w}"), {}, [], None
    try:
        for b, port in builds.items():
            sides[b] = Side(port, f"j{w}")
            s = Small(pg, sides[b], d, end)
            k = s.bad() or s.bad()
            if k:
                again.append(b)
                first = first or (b, s)
        if not first:
            return dict(again=[])
        b, s = first
        s.run()
        s.end = time.time() + 60
        k = s.bad() or s.kind
        out = dict(again=again, on=b, kind=k, ddl=s.ddl, msgs=s.msgs, tries=s.tries, ordered=s.ordered, want=[s.want[0], s.want[1][:25], s.want[2][:600], len(s.want[1]), round(s.want[3], 2)],
                   got=[s.got[0], s.got[1][:25], s.got[2][:3000], len(s.got[1]), round(s.got[3], 2)])
        # Whether the small case, too, is one of both builds.
        if len(again) == 2:
            t = Small(pg, sides["plain"], d, end)
            t.ddl, t.msgs = s.ddl, s.msgs
            out["again"] = ["checked"] + ["plain"] * bool(t.bad())
        out["plan"], out["pg_plan"] = explain(sides[b], s), explain(pg, s)
        return out
    finally:
        for x in [pg, *sides.values()]:
            if x.c:
                x.c.close()
            x.admin(f"DROP DATABASE IF EXISTS {x.db} WITH (FORCE)")


def main():
    commit, src, dst, secs = sys.argv[1], sys.argv[2], sys.argv[3], float(sys.argv[4])
    each, workers = float(sys.argv[5]) if len(sys.argv) > 5 else 60, int(sys.argv[6]) if len(sys.argv) > 6 else 3
    node.ME, node.COMMIT, node.KIND, node.TMP, node.PG_PORT, node.OUT = 0, commit, "", JUDGE, PG, JUDGE
    os.makedirs(node.TMP, exist_ok=True)
    pg = node.Postgres()
    pg.ensure()
    engines, end, lock, over = [], time.time() + secs, threading.Lock(), threading.Event()
    for k in range(2 * workers):
        e = node.Engine(k)
        e.kind = "plain" if k % 2 else "checked"
        engines.append(e)

    def keep():
        while not over.is_set():
            for e in engines:
                if not e.p or e.p.poll() is not None:
                    node.KIND = e.kind
                    e.ensure()
            over.wait(.5)

    def leave(*_):  # (Stopped from outside: the servers go with it.)
        for x in [*engines, pg]:
            node.end(x.p, node.signal.SIGKILL)
        os._exit(1)

    node.signal.signal(node.signal.SIGTERM, leave)
    kt = threading.Thread(target=keep)
    kt.start()
    finds = [(i, json.loads(l)) for i, l in enumerate(open(src))]
    alone = [x for x in finds if x[1]["bucket"] in ("slow", "hang")]
    todo = [x for x in finds if x not in alone][::-1]

    for k in range(2 * workers):
        for _ in range(120):
            if node.up(PG + 1 + k):
                break
            time.sleep(.5)

    def work(w, items):
        while time.time() < end:
            with lock:
                if not items:
                    return
                i, d = items.pop()
            t = time.time()
            bad = d["bucket"] in ("rows", "order", "crash", "died") or "XX00" in str((d.get("got") or [""])[0])
            try:
                r = one(d, w, min(end, t + each * (1 + 2 * bad)))
            except Exception as e:
                r = dict(again=None, failed=repr(e)[:500])
            with lock, open(dst, "a") as f:
                f.write(json.dumps(dict(key=i, area=d["area"], seed=d.get("seed"), i=d.get("i", d.get("n")), bucket=d["bucket"], secs=round(time.time() - t, 1), **r)) + "\n")

    try:
        ts = [threading.Thread(target=work, args=(w, todo)) for w in range(workers)]
        for t in ts:
            t.start()
        for t in ts:
            t.join()
        work(0, alone)
    finally:
        over.set()
        kt.join()
        for e in engines:
            node.end(e.p)
        node.end(pg.p, node.signal.SIGINT)


if __name__ == "__main__":
    main()
