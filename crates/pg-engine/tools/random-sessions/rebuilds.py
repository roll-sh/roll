"""Concurrent index builds beside writers (area `rebuilds` of run.py; the engine alone: what a sequential scan finds under the same
snapshot is the test). Sessions insert, update and delete, alone and in transactions with savepoints, while one builds and rebuilds
the table's indexes with CREATE INDEX CONCURRENTLY and REINDEX CONCURRENTLY, plain, unique, partial and over an expression, and drops
them. After each build every index has to hold each row once, under the value it has, no two rows may have one value under a valid
unique index, and an ivfflat index of one list (where the server has pgvector) gives every row. An entry left behind stays: nothing later
looks for it."""
import collections, json, random, threading, time
from conn import Conn

INDEXES = {"bk": "b (k)", "bt": "b (t)", "bu": "UNIQUE b (u)", "bp": "b (k) WHERE n < 3", "be": "b ((k + n))", "bi": "b (t) INCLUDE (k)", "bv": "b USING ivfflat (v vector_l2_ops) WITH (lists = 1)"}
KEYS = {"bk": ("k", ""), "bt": ("t", ""), "bu": ("u", ""), "bp": ("k", " AND n < 3"), "be": ("k + n", ""), "bi": ("t", "")}


def failed(r):
    return r is None or any(x.startswith("ERR") for x in r[:1])


def make(name):
    d = INDEXES[name]
    return f"CREATE {'UNIQUE ' if d.startswith('UNIQUE') else ''}INDEX CONCURRENTLY {name} ON {d.replace('UNIQUE ', '')}"


def main(port, seed, secs, path):
    db, end, cnt, bad, lock, R = f"rb_{port}", time.time() + secs, collections.Counter(), [], threading.Lock(), random.Random(seed)
    c = Conn(port)
    c.q(f"DROP DATABASE IF EXISTS {db} WITH (FORCE)", 60)
    c.q(f"CREATE DATABASE {db}", 60)
    c.close()
    c = Conn(port, db)
    rows, vector = R.choice([60, 300, 3000]), not failed(c.q("CREATE EXTENSION vector", 60))
    names = [n for n in INDEXES if vector or n != "bv"]
    v = lambda x: f", '[{x},{x % 7}]'" if vector else ""
    for q in (f"CREATE TABLE b (id serial PRIMARY KEY, k int, n int DEFAULT 0, t text, u int, v {'vector(2)' if vector else 'text'})", f"INSERT INTO b (k, t, u, v) SELECT i % 200, 'w' || i % 300, i, {'ARRAY[i % 200, i % 7]::vector' if vector else 'NULL'} FROM generate_series(1, {rows}) i",
              *(make(n).replace(" CONCURRENTLY", "") for n in names), "ANALYZE b"):
        r = c.q(q, 60)
        assert not failed(r), (q, r)

    def over():
        return time.time() > end or len(bad) >= 3

    def writer(k):
        r, c = random.Random(f"{seed}-{k}"), Conn(port, db)
        c.q("SET deadlock_timeout = '100ms'")

        def write():
            i, f, x = r.randrange(1, rows + rows // 10), r.randrange(300), r.random()
            a = c.q(f"INSERT INTO b (k, t, u{', v' if vector else ''}) VALUES ({f % 200}, 'w{f}', {r.randrange(rows * 9)}{v(f)})" if x < .3 else f"UPDATE b SET k = {f % 200} WHERE id = {i}" if x < .4 else f"UPDATE b SET v = {v(f)[2:] or 'NULL'} WHERE id = {i}" if x < .5 else f"UPDATE b SET n = (n + 1) % 5 WHERE id = {i}" if x < .6 else
                    f"UPDATE b SET t = 'w{f}', u = {r.randrange(10 ** 9)} WHERE id = {i}" if x < .7 else f"UPDATE b SET u = {f} WHERE id = {i}" if x < .75 else f"DELETE FROM b WHERE id = {i}" if x < .85 else
                    f"UPDATE b SET (k, t) = ({f % 200}, 'w{f}') WHERE id BETWEEN {i} AND {i + 20}", 40)
            with lock:
                cnt["queries"] += 1
                if a is None:
                    bad.append(dict(bucket="hang", what="stuck", sql="a write beside a concurrent build", got=""))
                elif failed(a):
                    cnt[a[0][4:9]] += 1
                    if a[0][4:9] not in ("40001", "40P01", "23505"):
                        bad.append(dict(bucket="damage", what="error", sql="a write beside a concurrent build", got=a[0]))
            return not failed(a)

        while not over():
            if r.random() < .3:
                write()
                continue
            c.q("BEGIN" + r.choice(["", "", " ISOLATION LEVEL REPEATABLE READ", " ISOLATION LEVEL SERIALIZABLE"]))
            for _ in range(r.randrange(1, 6)):
                if not write():
                    break
                if r.random() < .2:
                    c.q("SAVEPOINT a")
                    write()
                    c.q("ROLLBACK TO a")
            c.q(r.choice(["COMMIT", "COMMIT", "ROLLBACK"]), 40)

    def check(done):
        c = Conn(port, db)
        c.q("BEGIN ISOLATION LEVEL REPEATABLE READ")
        for name in c.q("SELECT indexrelid::regclass FROM pg_index WHERE indrelid = 'b'::regclass AND indisvalid", 20):
            if name == "bu":
                two = c.q("SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL enable_bitmapscan = off; SELECT u, count(*) FROM b WHERE u IS NOT NULL GROUP BY u HAVING count(*) > 1 LIMIT 3; RESET enable_indexscan; RESET enable_indexonlyscan; RESET enable_bitmapscan", 60)
                if two and not failed(two):
                    bad.append(dict(bucket="damage", what="two rows with one value under a valid unique index", sql=done, got=str(two)))
            if name == "bv":
                a = c.q("SET LOCAL enable_seqscan = off; SET LOCAL enable_sort = off; SELECT count(*), count(DISTINCT id), sum(id) FROM (SELECT id FROM b WHERE v IS NOT NULL ORDER BY v <-> '[3,3]' OFFSET 0) z", 60)
                n = c.q("SET LOCAL enable_seqscan = on; SET LOCAL enable_sort = on; SET LOCAL enable_indexscan = off; SELECT count(*), count(DISTINCT id), sum(id) FROM b WHERE v IS NOT NULL; RESET enable_indexscan", 60)
                if a != n and not failed(a):
                    bad.append(dict(bucket="damage", what="index bv isn't its table", sql=done, got=str((a, n))))
            if name not in KEYS:
                continue
            key, w = KEYS[name]
            q = f"SELECT count(*), count(DISTINCT id), sum(id), sum(hashtextextended(x::text, id)::numeric) FROM (SELECT id, {key} AS x FROM b WHERE {key} IS NOT NULL{w} ORDER BY {key} OFFSET 0) z"
            got = []
            for on in ("on", "off"):  # (The other indexes with this key are out of the way: each is found by itself.)
                c.q("SAVEPOINT a")
                if on == "on":
                    c.q("SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_sort = off")
                else:
                    c.q("SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL enable_bitmapscan = off")
                got.append(c.q(q, 60))
                c.q("ROLLBACK TO a")
            with lock:
                cnt["queries"] += 2
                cnt["checked"] += 1
                if got[0] != got[1] and not (failed(got[0]) and got[0] and got[0][0][4:6] == "40"):
                    bad.append(dict(bucket="damage", what=f"index {name} isn't its table", sql=done, got=str(got)[:1200]))
        c.q("COMMIT")
        c.close()

    def builds():
        c = Conn(port, db)
        while not over():
            n = R.choice(names)
            qs = R.choice([[f"REINDEX INDEX CONCURRENTLY {n}"], ["REINDEX TABLE CONCURRENTLY b"], [f"DROP INDEX CONCURRENTLY IF EXISTS {n}", make(n)], [f"DROP INDEX CONCURRENTLY IF EXISTS {n}", make(n)]])
            for q in qs:
                a = c.q(q, 60)
                cnt["queries"] += 1
                if a is None:
                    bad.append(dict(bucket="hang", what="stuck", sql=q, got=""))
                    return
                if failed(a):  # (A unique build that meets two rows with a value, a deadlock: the index is INVALID, and goes.)
                    cnt[a[0][4:9]] += 1
                    if a[0][4:9] not in ("23505", "40P01", "42P01"):
                        bad.append(dict(bucket="damage", what="error", sql=q, got=a[0]))
                    for x in c.q("SELECT indexrelid::regclass FROM pg_index WHERE indrelid = 'b'::regclass AND NOT indisvalid", 20):
                        c.q(f"DROP INDEX {x}", 60)
                else:
                    cnt["builds"] += 1
            check("; ".join(qs))
            time.sleep(R.random() * .05)

    def guarded(f, *a):
        try:
            f(*a)
        except Exception as x:
            with lock:
                bad.append(dict(bucket="damage", what="client", sql="", got=repr(x)))

    ts = [threading.Thread(target=guarded, args=(writer, k)) for k in range(R.choice([2, 5, 8]))] + [threading.Thread(target=guarded, args=(builds,))]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    with open(path, "a") as f:
        f.writelines(json.dumps(b) + "\n" for b in bad)
    print(json.dumps(dict(area="rebuilds", counts=cnt)))
