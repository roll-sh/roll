#!/usr/bin/env python3
"""Statements that don't end when told to: obey.py <engine port> <first seed> <seconds> <out.jsonl> [<area> ..]

Every query of run.py's areas, and joins of 10 to 18 relations that take long to plan (area `plan`), under a
statement_timeout of 50 ms, on the engine alone; now and then the end is asked for by pg_cancel_backend, pg_terminate_backend
or a CancelRequest from another connection. A statement that goes on for over a second after that (OBEY_MS) is written down with
all it takes to repeat it. Answers are not compared: that is run.py's. A statement that gives no answer in 15 s is given up, its
session with it."""
import collections, json, os, random, socket, struct, sys, time
os.environ["RANDOM_QUERIES_PG"] = sys.argv[1] if len(sys.argv) > 1 else "0"  # (wider.py reads the functions there are.)
import gen, run
from pgc import Conn, Gone

AREAS = [*sorted(run.KINDS), "classes", "constructs", "dml", "plan"]
LATE, WAIT, GIVE_UP = float(os.environ.get("OBEY_MS", "1000")) / 1000, .05, 15


class Plan:
    """Area `plan`: joins whose search is long. Chains, stars, cycles, cliques, outer joins and LATERAL items, partitions too."""

    class Schema:
        tz = "UTC"

        def __init__(s, r):
            s.r = r

        def ddl(s):
            o = []
            for t in range(4):
                o += [f"CREATE TABLE t{t} (id int PRIMARY KEY, a int, b int, c int)", f"INSERT INTO t{t} SELECT i, i % 7, i % 5, i % 3 FROM generate_series(1, 50) i", f"CREATE INDEX ON t{t} (a, b)", f"CREATE INDEX ON t{t} (b)"]
            o += ["CREATE TABLE t4 (id int, a int, b int, c int) PARTITION BY HASH (a)", *(f"CREATE TABLE t4_{i} PARTITION OF t4 FOR VALUES WITH (MODULUS 8, REMAINDER {i})" for i in range(8)), "INSERT INTO t4 SELECT * FROM t0"]
            return o + ["ANALYZE"]

    class G:
        def __init__(s, r, sc):
            s.r = r

        def query(s, area):
            r = s.r
            n, shape = r.randrange(10, 19), r.choice(["chain", "star", "cycle", "clique", "mixed"])
            col = lambda i: f"r{i}.{r.choice('abc')}"
            on, one = [], r.choice("abc")
            for i in range(1, n):
                j = {"chain": i - 1, "cycle": i - 1, "star": 0, "clique": 0}.get(shape, r.randrange(i))
                on.append(f"r{j}.{one} = r{i}.{one}" if shape == "clique" else f"{col(j)} {r.choice(['=', '=', '=', '=', '<'])} {col(i)}")
            if shape == "cycle":
                on.append(f"{col(n - 1)} = {col(0)}")
            text, where = "t0 r0", []
            for i in range(1, n):
                t, x = f"t{r.choice([0, 0, 1, 1, 2, 3, 4])}", r.random()
                if x < .7:
                    text, where = text + f" CROSS JOIN {t} r{i}", where + [on[i - 1]]
                elif x < .9:
                    text += f" {r.choice(['LEFT', 'LEFT', 'FULL']) if ' = ' in on[i - 1] else 'LEFT'} JOIN {t} r{i} ON {on[i - 1]}"
                else:
                    text += f" CROSS JOIN LATERAL (SELECT * FROM {t} x WHERE x.a = r{r.randrange(i)}.b LIMIT 3) r{i}"
                    where.append(on[i - 1])
            where += on[n - 1:] + [f"EXISTS (SELECT 1 FROM t1 y WHERE y.a = {col(r.randrange(n))})" for _ in range(r.choice([0, 0, 1, 2]))]
            return gen.Query(f"SELECT count(*) FROM {text}" + (" WHERE " + " AND ".join(where) if where else ""), [], {"plan"}, False)


def modes(q, r):
    if "plan" in q.tags:
        s = f"RESET ALL; SET geqo = {r.choice(['off', 'off', 'on'])}; SET join_collapse_limit = 20; SET from_collapse_limit = 20; SET enable_partitionwise_join = {r.choice(['on', 'off'])}"
        return [("simple", s, [(r.choice(["EXPLAIN ", ""]) + q.render(0), 0)])]
    return run.modes(q, r)


class Session(Conn):
    """A connection that knows its process id and its key, for a CancelRequest."""

    def msg(s):
        t, b = super().msg()
        if t == b"K":
            s.key = b
        return t, b

    def whole(s):
        """The answer's bytes up to ReadyForQuery, not taken apart: a million rows would count as seconds of the server's."""
        parts, last = [s.buf], s.buf[-6:]
        while last[:5] != b"Z\0\0\0\5":
            d = s.s.recv(1 << 20)
            if not d:
                raise Gone("closed")
            parts.append(d)
            last = (last + d)[-6:]
        s.buf = b"".join(parts)

    def request_cancel(s):
        c = socket.create_connection(("127.0.0.1", s.port), timeout=10)
        c.sendall(struct.pack("!ii", 8 + len(s.key), 80877102) + s.key)
        c.close()


def tell(c, admin, how):
    """Ends `c`'s statement 50 ms from now, the `how` way."""
    pid = struct.unpack("!i", c.key[:4])[0]
    until = time.time() + WAIT
    try:
        while (left := until - time.time()) > 0:
            c.s.settimeout(left)
            c.more()
            if c.buf[-6:-1] == b"Z\0\0\0\5":
                return  # (It has ended already.)
    except Gone:
        pass
    finally:
        c.s.settimeout(GIVE_UP)
    c.request_cancel() if how == "request" else admin.simple(f"SELECT pg_{how}_backend({pid})")


def one(c, admin, how, mode, msg):
    """Runs a message of run.py's modes and tells it to end: (seconds from then to its end, how it ended)."""
    t = time.time()
    try:
        c.send_ext(msg[0], msg[1], "x1") if mode == "ext" else c.send_simple(msg)
        if how != "timeout":
            tell(c, admin, how)
        c.whole()
        late = time.time() - t - WAIT
        at, end = 0, "rows"
        while at < len(c.buf):
            n = struct.unpack("!i", c.buf[at + 1:at + 5])[0] + 1
            if c.buf[at:at + 1] == b"E":
                end = c.err(c.buf[at + 5:at + n])[0]
            at += n
        c.buf = b""
        return late, end
    except (Gone, OSError) as e:
        return time.time() - t - WAIT, "57P01" if how == "terminate" and "timed out" not in str(e) else f"GONE {e}"


def main():
    port, seed, secs, path, areas = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]), sys.argv[4], sys.argv[5:] or AREAS
    end, n, out, worst = time.time() + secs, collections.Counter(), open(path, "a"), 0
    admin = Conn(port, timeout=GIVE_UP)
    while time.time() < end:
        for area in areas:
            if time.time() > end:
                break
            r, db = random.Random(f"{area}-{seed}"), f"obey_{area}_{seed}"
            kind = Plan if area == "plan" else run.KINDS.get(area, gen)
            sc = kind.Schema(r)
            admin.simple(f"DROP DATABASE IF EXISTS {db} WITH (FORCE)")
            made = run.answer(admin.simple(f"CREATE DATABASE {db}"))
            assert not made[0], made
            c = Conn(port, db, timeout=GIVE_UP)
            for q in sc.ddl():
                c.simple(q)
            c.close()
            admin.simple(f"ALTER DATABASE {db} SET timezone = '{sc.tz}'")
            c, g = Session(port, db, timeout=GIVE_UP), kind.G(r, sc)
            until = min(end, time.time() + max(4, secs / len(areas) / 4))
            for i in range(400):
                if time.time() > until:
                    break
                q = g.query(area)
                for mode, st, msgs in modes(q, random.Random(f"{area}-{seed}-{i}")):
                    how = r.choice(["timeout"] * 7 + ["request", "cancel", "terminate"])
                    try:
                        c.simple("ROLLBACK; SET statement_timeout = 0")
                        c.simple("DEALLOCATE ALL")
                        c.named.clear()
                        c.simple(st)
                        c.simple(f"SET statement_timeout = {50 if how == 'timeout' else 0}")
                    except Gone as e:
                        n["gone in SET"] += 1
                        c = Session(port, db, timeout=GIVE_UP)
                        continue
                    for msg, _ in msgs:
                        late, ended = one(c, admin, how, mode, msg)
                        n["statements"] += 1
                        n[f"{how}: {ended[:5]}"] += 1
                        worst = max(worst, late)
                        if late > LATE or ended.startswith("GONE"):
                            n["late"] += 1
                            out.write(json.dumps(dict(area=area, seed=seed, i=i, how=how, mode=mode, settings=st, late=round(late, 2), ended=ended, sql=msg if isinstance(msg, str) else msg[0], params=None if isinstance(msg, str) else msg[1])) + "\n")
                            out.flush()
                        if ended.startswith("GONE") or ended == "57P01":
                            c.close()
                            c = Session(port, db, timeout=GIVE_UP)
                            break
            c.close()
            admin.simple(f"DROP DATABASE IF EXISTS {db} WITH (FORCE)")
            n["schemas"] += 1
        seed += 1
    print(json.dumps(dict(next=seed, worst=round(worst, 2), counts=n)))


if __name__ == "__main__":
    main()
