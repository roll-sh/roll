"""Index scans beside writers (area `indexes` of run.py; the engine alone: a sequential scan under the same snapshot is the test).
Eight sessions write a table with indexes of every method (whole ones, partial ones, over expressions), alone, in transactions with
savepoints, and after another session has committed since their snapshot; between their writes each asks a query of an index, by an
index scan or a bitmap, and again by a sequential scan. Other rows, or an error only one of them raises, is a find."""
import collections, json, random, threading, time
from conn import Conn

SETUP = """CREATE TABLE s (id serial PRIMARY KEY, p point, r int4range, b box, t text, a int[], j jsonb, v tsvector, n int DEFAULT 0, k int) WITH (fillfactor = 60);
CREATE FUNCTION rr(i int, w int) RETURNS int4range LANGUAGE sql IMMUTABLE AS 'SELECT int4range(i, i + w)'"""
ROWS = "SELECT point(i % 40, i / 40), int4range(i % 300, i % 300 + 9), box(point(i % 300, 0), point(i % 300 + 9, 5)), 'w' || i % 300, ARRAY[i % 200, i % 77], jsonb_build_object('a', i % 200, 'b', i % 7), to_tsvector('simple', 'w' || i % 300 || ' x' || i % 7), i % 5, i % 200 FROM generate_series({}, {}) i"
COLS = "p, r, b, t, a, j, v, n, k"
# (method and column, a condition of it: x and y are small numbers)
KINDS = [
    ("gist (p)", "p <@ box(point({x}, {y}), point({x} + 3, {y} + 4))"), ("gist (r)", "r && int4range({w}, {w} + 3)"), ("gist (b)", "b && box(point({w}, 0), point({w} + 3, 1))"),
    ("gist (rr(k, 4))", "rr(k, 4) @> {x}"), ("spgist (p)", "p <@ box(point({x}, {y}), point({x} + 3, {y} + 4))"), ("spgist (r)", "r && int4range({w}, {w} + 3)"),
    ("spgist (t)", "t = 'w{w}'"), ("spgist (t)", "t ^@ 'w{x}'"), ("spgist (b)", "b && box(point({w}, 0), point({w} + 3, 1))"), ("gin (a)", "a @> ARRAY[{x}]"), ("gin (a)", "a && ARRAY[{x}, {w}]"),
    ("gin (j)", "j @> '{{\"a\": {x}}}'"), ("gin (j jsonb_path_ops)", "j @> '{{\"a\": {x}}}'"), ("gin (v)", "v @@ 'w{w}'::tsquery"), ("gin (to_tsvector('simple', t))", "to_tsvector('simple', t) @@ 'w{w}'::tsquery"),
    ("brin (id) WITH (pages_per_range = 2)", "id BETWEEN {w} AND {w} + 40"), ("btree (k, n)", "k = {x}"), ("btree (t)", "t = 'w{w}'"), ("hash (t)", "t = 'w{w}'"), ("btree ((k + n))", "k + n = {x}")]
PARTIAL = ["k < 60", "n < 3", "t IS NOT NULL", "a[1] < 100"]
SCANS = {n: "; ".join(f"SET LOCAL enable_{x} = {'on' if x in on else 'off'}" for x in ("seqscan", "indexscan", "indexonlyscan", "bitmapscan"))
         for n, on in {"either": ("indexscan", "indexonlyscan", "bitmapscan"), "index": ("indexscan", "indexonlyscan"), "bitmap": ("bitmapscan",), "plain": ("seqscan",)}.items()}


def main(port, seed, secs, path):
    db, end, cnt, bad, lock, R = f"ix_{port}", time.time() + secs, collections.Counter(), [], threading.Lock(), random.Random(seed)
    c = Conn(port)
    c.q(f"DROP DATABASE IF EXISTS {db} WITH (FORCE)", 60)
    c.q(f"CREATE DATABASE {db}", 60)
    c.close()
    c = Conn(port, db)
    kinds = [(ix, cond, R.choice(PARTIAL) if R.random() < .5 else None) for ix, cond in R.sample(KINDS, 7)]
    ddl = [f"CREATE INDEX i{i} ON s USING {ix}" + (f" WHERE {w}" if w else "") for i, (ix, _, w) in enumerate(kinds)]
    for q in [*SETUP.split(";\n"), f"INSERT INTO s ({COLS}) " + ROWS.format(1, 3000), *ddl, "ANALYZE s"]:
        r = c.q(q, 60)
        assert not failed(r), (q, r)

    def count(r):
        with lock:
            cnt["queries"] += 1
            if failed(r):
                cnt[r[0][4:9] if r else "none"] += 1
        return not failed(r)

    def session(k):
        r, c = random.Random(f"{seed}-{k}"), Conn(port, db)
        c.q("SET deadlock_timeout = '100ms'")

        def write():
            i, x, f = r.randrange(1, 3400), r.random(), r.randrange(300)
            return count(c.q(f"INSERT INTO s ({COLS}) " + ROWS.format(f, f) if x < .35 else f"UPDATE s SET p = point({f % 40}, {f % 77}) WHERE id = {i}" if x < .45 else f"UPDATE s SET n = n + 1 WHERE id = {i}" if x < .6 else
                             f"UPDATE s SET r = int4range({f}, {f + 9}), t = 'w{f}', a = ARRAY[{f % 200}, 3] WHERE id = {i}" if x < .7 else f"UPDATE s SET k = {f % 200}, j = '{{\"a\": {f % 200}}}', v = 'w{f} x1' WHERE id = {i}" if x < .8 else
                             f"DELETE FROM s WHERE id = {i}" if x < .93 else f"UPDATE s SET ({COLS}) = ({ROWS.format(f, f)}) WHERE id BETWEEN {i} AND {i + 20}", 40))

        def look(how):
            _, cond, w = r.choice(kinds)
            cond = cond.format(x=r.randrange(38), y=r.randrange(76), w=r.randrange(300)) + (f" AND {w}" if w else "")
            q = f"SELECT id, k, n, t, p::text, r::text, a::text FROM s WHERE {cond} ORDER BY id" if r.random() < .7 else f"SELECT count(*), sum(id), max(k) FROM s WHERE {cond}"
            scan = SCANS[r.choice(["either", "index", "bitmap"])]
            got = []
            for s in (scan, SCANS["plain"]):
                for x in s.split("; "):
                    c.q(x)
                got.append(c.q(q, 40))
                if not count(got[-1]):
                    break
            if got[0] is None or got[-1] is None:
                note("hang", q, how, scan, got)
            elif got[0][:1] and got[0][0].startswith("ERR"):
                if got[0][0][4:6] != "40":
                    note("damage", q, how, scan, got)
                return False
            elif got[0] != got[1]:
                if not failed(got[1]):
                    note("damage", q, how, scan, [[x for x in got[0] if x not in got[1]][:4], [x for x in got[1] if x not in got[0]][:4]])
                return False
            with lock:
                cnt["compared"] += 2
            return True

        def note(bucket, q, how, scan, got):
            with lock:
                bad.append(dict(bucket=bucket, what="another answer by the index", sql="; ".join(ddl) + "; " + scan + "; " + q, got=f"{how}: {got}"[:1500]))

        while time.time() < end and len(bad) < 5:
            level = r.choice(["REPEATABLE READ", "REPEATABLE READ", "REPEATABLE READ", "SERIALIZABLE"])
            if r.random() < .35:
                write()
            c.q("BEGIN ISOLATION LEVEL " + level)
            how, ok = level, look(level)
            for _ in range(r.randrange(6)):
                if not ok:
                    break
                if r.random() < .5:
                    ok, how = write(), level + ", its own writes too"
                else:
                    ok = look(how)
                if ok and r.random() < .12:
                    c.q("SAVEPOINT a")
                    if write():
                        look(how + ", in a savepoint")
                    c.q("ROLLBACK TO a")
            c.q(r.choice(["COMMIT", "COMMIT", "ROLLBACK"]))
            if k == 0 and r.random() < .02:
                c.q(r.choice(["VACUUM s", "ANALYZE s", "VACUUM (FREEZE) s", "REINDEX INDEX CONCURRENTLY i0"]), 60)

    def guarded(k):
        try:
            session(k)
        except Exception as x:
            with lock:
                bad.append(dict(bucket="damage", what="client", sql="", got=repr(x)))

    ts = [threading.Thread(target=guarded, args=(k,)) for k in range(8)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    with open(path, "a") as f:
        f.writelines(json.dumps(b) + "\n" for b in bad)
    print(json.dumps(dict(area="indexes", counts=cnt)))


def failed(r):
    return r is None or any(x.startswith("ERR") for x in r[:1])
