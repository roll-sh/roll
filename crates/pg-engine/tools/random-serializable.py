#!/usr/bin/env python3
"""Random SERIALIZABLE transactions, one statement at a time, and whether what they committed has a serial order.

    tools/random-serializable.py <roll-engine binary> [--seconds <n>] [--seed <n>] [--cpus <list>] [--ways <a,b,..>]
    tools/random-serializable.py --port <the server's> [--reference <18.6's>] [--seconds ..] [--seed ..] [--ways ..] [--farm <file>]

Three or four transactions of a few small statements on eight rows, interleaved at random by one thread, their rows found by a
sequential scan or an index of every kind. Read write, READ ONLY or READ ONLY DEFERRABLE; with savepoints rolled back to and
released, and gone on from after an error; ended by COMMIT, ROLLBACK, or PREPARE TRANSACTION and COMMIT / ROLLBACK PREPARED later
(needs max_prepared_transactions >= 4). Every serial order of the committed ones is tried on a model of the statements: one must give
each of them the rows it read, and the table as it is. A list without one is played three times more, and three times on 18.6, which says
whether it is ours alone. No clock enters into it, nor do races inside a commit: those are tools/serializable-stress.py's.

Exit status 0: every list has an order; 1: some haven't (`seed <n>: ... <n> different` counts them); 2: the run itself went wrong.
On a build of 2026-12-25 one list in 93 had none (agent 374). A GiST index over a table with VACUUMed gaps has a known one these rows
don't reach (HANDOFF, "Predicate locks beside DDL, page splits and a restart").
"""
import argparse, collections, itertools, json, os, random, select, subprocess as sp, sys, tempfile, time

TOOLS = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
sys.path.insert(0, TOOLS + "/random-queries")
from pgc import Conn

PG = "postgres@sha256:77f585114c32fbca283dc835b0596f4e52b51b4c6662d7810b2f4084f60a1873"

# How rows are found: the index, the condition on keys lo to hi, and whether it asks for one key.
WAYS = {
    "seq": (None, "k BETWEEN {lo} AND {hi}", False),
    "btree": ("btree (k)", "k BETWEEN {lo} AND {hi}", False),
    "btree eq": ("btree (k)", "k = {lo}", True),
    "btree in": ("btree (k)", "k IN ({lo}, {hi})", False),
    "bitmap": ("btree (k)", "k BETWEEN {lo} AND {hi}", False),
    "include": ("btree (k) INCLUDE (v)", "k BETWEEN {lo} AND {hi}", False),
    "partial": ("btree (k) WHERE v < 100", "k BETWEEN {lo} AND {hi} AND v < 100", False),
    "expression": ("btree ((k + 0))", "(k + 0) BETWEEN {lo} AND {hi}", False),
    "hash": ("hash (k)", "k = {lo}", True),
    "gist": ("gist (p)", "p <@ box '(({lo},-1),({hi},1))'", False),
    "spgist": ("spgist (p)", "p <@ box '(({lo},-1),({hi},1))'", False),
    "gin": ("gin (a)", "a && ARRAY(SELECT generate_series({lo}, {hi}))", False),
    "gin, no pending list": ("gin (a) WITH (fastupdate = off)", "a @> ARRAY[{lo}]", True),
    "brin": ("brin (k)", "k BETWEEN {lo} AND {hi}", False),
}

OK = ("40001", "40P01", "55P03", "25P02")


def result(x):
    """(rows, sqlstate) of what a message answered."""
    e = next((y[2] for y in x if y[2]), None)
    return ([] if e else [r for y in x for r in y[1]]), e


def q(c, s):
    return result(c.simple(s))


def must(c, s):
    rows, e = q(c, s)
    assert not e, (e, s)
    return rows


def make(r, ways):
    """A list: the way of reading, the transactions, and whose turn it is at each step."""
    way = r.choice(ways)
    one = WAYS[way][2]
    txs = []
    for _ in range(r.choice((3, 3, 4))):
        mode = r.choices(("rw", "ro", "def"), (75, 15, 10))[0]
        steps, depth = [], 0
        for _ in range(r.randint(2, 5)):
            z = r.random()
            if z < 0.12:
                steps.append(["savepoint"])
                depth += 1
            elif z < 0.22 and depth:
                steps.append([r.choice(("rollback to", "rollback to", "release"))])
                depth -= steps[-1][0] == "release"
            lo, k, ident = r.randrange(8), r.randrange(8), r.randint(1, 8)
            hi = lo if one else min(7, lo + r.randrange(4))
            kind = "read" if mode != "rw" else r.choices(("read", "row", "insert", "move", "bump", "delete", "move row"), (42, 8, 18, 14, 8, 5, 5))[0]
            if mode != "rw" and r.random() < 0.2:
                kind = "row"
            steps.append([kind, lo, hi, k, ident])
        end = r.choices(("commit", "rollback", "prepared", "undone"), (74, 4, 18, 4))[0]
        steps += [["prepare"], ["commit prepared" if end == "prepared" else "rollback prepared"]] if end in ("prepared", "undone") else [[end]]
        txs.append(dict(mode=mode, steps=steps, goes_on=r.random() < 0.6))
    order = [i for i, t in enumerate(txs) for _ in range(len(t["steps"]) + 1)]
    r.shuffle(order)
    return dict(way=way, txs=txs, order=order)


class Side:
    """One server: its connections, its tables, and playing a list there."""

    def __init__(self, port, tag):
        self.port, self.tag, self.played = port, tag, collections.Counter()
        self.c = [Conn(port, timeout=40) for _ in range(5)]
        for c in self.c:
            must(c, "SET client_min_messages = error; SET lock_timeout = '25ms'")

    def sql(self, st, where, new):
        kind, lo, hi, k, ident = st
        w = where.format(lo=lo, hi=hi)
        to = f"k = {k}, p = point({k}, 0), a = ARRAY[{k}]"
        return {
            "read": f"SELECT id, k, v FROM {self.t} WHERE {w}",
            "row": f"SELECT id, k, v FROM {self.t} WHERE id = {ident}",
            "insert": f"INSERT INTO {self.t} VALUES ({new}, {k}, 0, point({k}, 0), ARRAY[{k}])",
            "move": f"UPDATE {self.t} SET {to} WHERE {w}",
            "bump": f"UPDATE {self.t} SET v = v + 1 WHERE {w}",
            "delete": f"DELETE FROM {self.t} WHERE {w}",
            "move row": f"UPDATE {self.t} SET {to} WHERE id = {ident}",
        }[kind]

    def play(self, spec):
        """(does a serial order explain it, the story, how each transaction ended)"""
        way, txs = spec["way"], spec["txs"]
        index, where, _ = WAYS[way]
        self.t = f"{self.tag}_{list(WAYS).index(way)}"
        o, n = self.c[4], len(txs)
        self.played[way] += 1
        if self.played[way] % 60 == 1:
            must(o, f"DROP TABLE IF EXISTS {self.t}; CREATE TABLE {self.t} (id int PRIMARY KEY, k int, v int, p point, a int[]) WITH (autovacuum_enabled = off)")
            index and must(o, f"CREATE INDEX ON {self.t} USING {index}")
        must(o, f"DELETE FROM {self.t}; INSERT INTO {self.t} SELECT i, i % 8, 0, point(i % 8, 0), ARRAY[i % 8] FROM generate_series(1, 8) i")
        scans = {"seq": "SET enable_seqscan = on; SET enable_indexscan = off; SET enable_bitmapscan = off", "bitmap": "SET enable_seqscan = off; SET enable_indexscan = off; SET enable_bitmapscan = on"}
        for c in self.c[:n]:
            must(c, scans.get(way, "SET enable_seqscan = off; SET enable_indexscan = on; SET enable_bitmapscan = off"))
        at, ended, waits = [-1] * n, [None] * n, [None] * n
        did, story, open_sp = [[] for _ in range(n)], [], [[] for _ in range(n)]
        queue, turns = collections.deque(enumerate(spec["order"], 100)), 0

        def done(i, st, new, sql, rows, e):
            story.append(f"{i}: {sql} -> {e or [tuple(map(int, x)) for x in rows]}")
            c, sp = self.c[i], open_sp[i]
            if e:
                assert e in OK, (e, story)
                if st[0] not in ("commit", "prepare", "rollback") and sp and txs[i]["goes_on"] and e != "25P02":
                    # Goes on from its last savepoint.
                    must(c, f"ROLLBACK TO s{len(sp)}")
                    did[i].append(("rollback to", len(sp), None, None))
                    story.append(f"{i}: ROLLBACK TO s{len(sp)}")
                    return
                ended[i] = e
                q(c, "ROLLBACK")
            elif st[0] in ("commit", "commit prepared"):
                ended[i] = "committed"
            elif st[0] in ("rollback", "rollback prepared"):
                ended[i] = "rolled back"
            elif st[0] in ("savepoint", "rollback to", "release"):
                did[i].append((st[0], len(sp), None, None))
                if st[0] == "release":
                    sp.pop()
            elif st[0] not in ("begin", "prepare"):
                did[i].append((st[0], st, new, {tuple(map(int, x)) for x in rows}))

        while queue:
            new, i = queue.popleft()
            turns += 1
            if ended[i]:
                continue
            c = self.c[i]
            if waits[i]:
                # A DEFERRABLE one's first statement, still waiting for a safe snapshot.
                alone = all(ended[j] or j == i or waits[j] for j in range(n))
                if c.buf or select.select([c.s], [], [], 20 if alone else 0.002)[0]:
                    st, was, sql = waits[i]
                    waits[i] = None
                    done(i, st, was, sql + " (waited)", *result(c.read()))
                    if ended[i]:
                        continue
                else:
                    assert not alone, ("nobody is left to wait for", story)
                    queue.append((new, i))
                    continue
            at[i] += 1
            if at[i] == 0:
                sql = "BEGIN ISOLATION LEVEL SERIALIZABLE" + {"rw": "", "ro": " READ ONLY", "def": " READ ONLY DEFERRABLE"}[txs[i]["mode"]]
                done(i, ["begin"], new, sql, *q(c, sql))
                continue
            st, gid, sp = txs[i]["steps"][at[i] - 1], f"{self.tag}_{i}", open_sp[i]
            if st[0] == "savepoint":
                sp.append(1)
                sql = f"SAVEPOINT s{len(sp)}"
            elif st[0] in ("rollback to", "release"):
                if not sp:
                    continue
                sql = f"{'ROLLBACK TO' if st[0] == 'rollback to' else 'RELEASE'} s{len(sp)}"
            elif len(st) == 1:
                sql = {"commit": "COMMIT", "rollback": "ROLLBACK", "prepare": f"PREPARE TRANSACTION '{gid}'", "commit prepared": f"COMMIT PREPARED '{gid}'", "rollback prepared": f"ROLLBACK PREPARED '{gid}'"}[st[0]]
            else:
                sql = self.sql(st, where, new)
                if txs[i]["mode"] == "def" and not any(d[3] is not None for d in did[i]):
                    c.send_simple(sql)
                    if not select.select([c.s], [], [], 0.004)[0]:
                        waits[i] = (st, new, sql)
                        story.append(f"{i}: {sql} waits")
                        continue
                    done(i, st, new, sql, *result(c.read()))
                    continue
            done(i, st, new, sql, *q(c, sql))
        assert all(ended), (ended, story)
        table = {int(a): (int(b), int(v)) for a, b, v in must(o, f"SELECT id, k, v FROM {self.t}")}
        yes = [i for i in range(n) if ended[i] == "committed"]
        for perm in itertools.permutations(yes):
            rows = {i: (i % 8, 0) for i in range(1, 9)}
            for i in perm:
                rows = replay(rows, did[i], way)
                if rows is None:
                    break
            else:
                if rows == table:
                    return True, story, ended
        return False, story + [f"the table: {sorted(table.items())}"], ended


def replay(rows, did, way):
    """The transaction alone on `rows`: the rows after it, or None when it would have read something else."""
    rows, saved = dict(rows), []
    for kind, st, new, got in did:
        if kind == "savepoint":
            saved.append(dict(rows))
            continue
        if kind == "rollback to":
            rows = dict(saved[st - 1])
            del saved[st:]
            continue
        if kind == "release":
            saved.pop()
            continue
        _, lo, hi, k, ident = st
        if kind in ("row", "move row"):
            hit = [ident] if ident in rows else []
        elif way == "btree in":
            hit = [i for i, (x, _) in rows.items() if x in (lo, hi)]
        else:
            hit = [i for i, (x, _) in rows.items() if lo <= x <= hi]
        if kind in ("read", "row"):
            if {(i, *rows[i]) for i in hit} != got:
                return None
        elif kind == "insert":
            rows[new] = (k, 0)
        else:
            for i in hit:
                x, v = rows.pop(i)
                if kind != "delete":
                    rows[i] = (x, v + 1) if kind == "bump" else (k, v)
    return rows


def docker(*args):
    r = sp.run(("docker", *args), capture_output=True, text=True)
    if r.returncode:
        raise RuntimeError(r.stderr)


def take_port():
    return int(sp.run((TOOLS + "/ports.sh", "take", str(os.getpid()), "1"), capture_output=True, text=True).stdout.strip().split(",")[0])


def answers(port, alive):
    for _ in range(300):
        try:
            return Conn(port).close()
        except Exception:
            assert alive(), "the server ended as it started"
            time.sleep(0.2)
    raise RuntimeError(f"nothing answers on port {port}")


class Reference:
    """18.6, started when it is first asked."""

    def __init__(self, port, cpus):
        self.port, self.cpus, self.name = port, cpus, None

    def get(self):
        if not self.port:
            port = take_port()
            self.name = f"random-serializable-{port}"
            docker("run", "-d", "--name", self.name, "--network", "host", "--cpuset-cpus", self.cpus, "--memory", "2g", "-e", "POSTGRES_HOST_AUTH_METHOD=trust", PG,
                   "-c", f"port={port}", "-c", "listen_addresses=127.0.0.1", "-c", "fsync=off", "-c", "max_prepared_transactions=20")
            answers(port, lambda: True)
            time.sleep(1)  # (The image's first server stops once its setup is done.)
            answers(port, lambda: True)
            self.port = port
        return self.port

    def end(self):
        if self.name:
            docker("rm", "-f", "-v", self.name)


def run(a, port, reference):
    r, tag = random.Random(f"serializable/{a.seed}"), f"rs_{os.getpid()}_{a.seed}"
    ways = [w for w in a.ways.split(";") if w] or list(WAYS)
    me, there, count, found, end = Side(port, tag), None, collections.Counter(), [], time.time() + a.seconds
    while time.time() < end and len(found) < 5:
        spec = make(r, ways)
        good, story, ended = me.play(spec)
        count["lists"] += 1
        count.update(ended)
        if good:
            continue
        again = sum(not me.play(spec)[0] for _ in range(3))
        what = [f"{spec['way']}: {ended}, no serial order gives this; again {again} times of 3"]
        try:
            there = there or Side(reference.get(), tag)
            other = [there.play(spec) for _ in range(3)]
            what.append(f"on 18.6: {['a serial order' if x[0] else 'none' for x in other]}, {other[0][2]}")
        except Exception as e:
            what.append(f"on 18.6: not asked, {e!r}")
        found.append(what + story + [json.dumps(spec)])
    for s in filter(None, (me, there)):
        for i in range(len(WAYS)):
            q(s.c[4], f"DROP TABLE IF EXISTS {tag}_{i}")
    return count, found


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("engine", nargs="?")
    p.add_argument("--port", type=int)
    p.add_argument("--reference", type=int)
    p.add_argument("--seconds", type=float, default=55)
    p.add_argument("--seed", default=str(int(time.time())))
    p.add_argument("--cpus", default="0-5,18-23")
    p.add_argument("--ways", default="", help="by ;")
    p.add_argument("--farm", help="a turn of the test farm (tools/farm/node.py): finds as JSON lines into this file, the counts as the last line")
    a = p.parse_args()
    if bool(a.engine) == bool(a.port):
        p.error("a roll-engine binary, or --port")
    server, reference, trouble, count, found = None, Reference(a.reference, a.cpus), None, collections.Counter(), []
    with tempfile.TemporaryDirectory(prefix="random-serializable-", ignore_cleanup_errors=True) as d:
        try:
            if a.engine:
                a.port = take_port()
                server = sp.Popen(["taskset", "-c", a.cpus, os.path.abspath(a.engine), "--data", d + "/data", "--listen", f"127.0.0.1:{a.port}", "--no-sync", "--cache-mb", "128", "-c", "max_prepared_transactions=20"],
                                  stdout=open(d + "/log", "w"), stderr=sp.STDOUT)
                answers(a.port, lambda: server.poll() is None)
            count, found = run(a, a.port, reference)
        except Exception as e:
            trouble = repr(e)
            if server and server.poll() is not None:
                trouble += f"; the engine ended, status {server.returncode}: " + open(d + "/log", errors="replace").read()[-2000:]
        finally:
            if server:
                server.terminate()
                server.wait(60)
            reference.end()
    for f in found:
        print("NOT SERIALIZABLE,", "\n    ".join(f))
    print(f"seed {a.seed}: {count['lists']} lists, {dict(count)}, {len(found)} different")
    if trouble:
        print("TROUBLE", trouble)
    if a.farm:
        with open(a.farm, "a") as f:
            f.writelines(json.dumps(dict(bucket="anomaly", what=x)) + "\n" for x in found)
            trouble and f.write(json.dumps(dict(bucket="broke", what=trouble)) + "\n")
        print(json.dumps(dict(area="orders", counts=dict(queries=count["committed"], refused=count["40001"]))))
    sys.exit(1 if found else 2 if trouble else 0)


main()
