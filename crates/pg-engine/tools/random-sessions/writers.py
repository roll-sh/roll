"""Writers of every kind at full speed beside a session of DDL (area `writers` of run.py; the engine alone, its rules are the
test). Odd seeds: constraints, indexes and columns come and go, and under a lock after each the rows must keep to it and every
index hold what its table does. Even seeds: partitions are detached, dropped, made and attached, a domain gets its CHECK: no row in
a table that was detached, outside its partition, or against the domain."""
import collections, json, random, threading, time
from conn import Conn

ONE = r"""CREATE TABLE p(id int PRIMARY KEY); INSERT INTO p SELECT generate_series(0,199); CREATE TABLE t(id bigserial, a int, b text); CREATE INDEX ti ON t(id);
CREATE TABLE q(id int, a int, b text) PARTITION BY RANGE(id); CREATE TABLE q0 PARTITION OF q FOR VALUES FROM (0) TO (50); CREATE TABLE q1(b text, z int, a int, id int); ALTER TABLE q1 DROP z; ALTER TABLE q ATTACH PARTITION q1 FOR VALUES FROM (50) TO (100);
CREATE TABLE par(id int, a int, b text); CREATE TABLE kid() INHERITS (par); INSERT INTO kid SELECT g, g, 'k' FROM generate_series(1,20) g;
CREATE FUNCTION pl(i int, v int) RETURNS int LANGUAGE plpgsql AS 'BEGIN INSERT INTO t(a,b) VALUES (v,''pl''); UPDATE t SET a=v WHERE id=i; RETURN 1; END';
CREATE FUNCTION sq(i int, v int) RETURNS int LANGUAGE sql AS 'INSERT INTO t(a,b) VALUES (v,''sq''); INSERT INTO q VALUES (i%100,v,''sq''); SELECT 1'"""
ONE_PREPARED = ["PREPARE a(int) AS INSERT INTO t(a,b) VALUES ($1,'pr')", "PREPARE b(int,int) AS UPDATE t SET a=$2,b=b WHERE id=$1", "PREPARE d(int,int) AS INSERT INTO q VALUES ($1,$2,'pr')"]
# (the change, how to undo it, rows that don't keep to it, the table to lock, what makes room for it)
TWICE = "DELETE FROM {0} x USING {0} y WHERE x.a=y.a AND x.ctid<>y.ctid"
CHANGES = [
    ("CREATE UNIQUE INDEX iu ON t(a)", "DROP INDEX iu", "SELECT a FROM t WHERE a IS NOT NULL GROUP BY a HAVING count(*)>1 LIMIT 3", "t", TWICE.format("t")),
    ("CREATE INDEX ia ON t(a)", "DROP INDEX ia", None, "t", None),
    ("ALTER TABLE t ADD CONSTRAINT k CHECK (a<200)", "ALTER TABLE t DROP CONSTRAINT k", "SELECT * FROM t WHERE a>=200 LIMIT 3", "t", "DELETE FROM t WHERE a>=200"),
    ("ALTER TABLE t ADD g int GENERATED ALWAYS AS (a*2) STORED", "ALTER TABLE t DROP g", "SELECT * FROM t WHERE g IS DISTINCT FROM a*2 LIMIT 3", "t", None),
    ("ALTER TABLE t ADD d int NOT NULL DEFAULT 7", "ALTER TABLE t DROP d", "SELECT * FROM t WHERE d IS DISTINCT FROM 7 LIMIT 3", "t", None),
    ("ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES p", "ALTER TABLE t DROP CONSTRAINT f", "SELECT * FROM t WHERE a IS NOT NULL AND NOT EXISTS (SELECT FROM p WHERE p.id=a) LIMIT 3", "t", "DELETE FROM t WHERE a>=200"),
    ("CREATE UNIQUE INDEX qu ON q1(a)", "DROP INDEX qu", "SELECT a FROM q1 GROUP BY a HAVING count(*)>1 LIMIT 3", "q1", TWICE.format("q1")),
    ("ALTER TABLE q1 ADD CONSTRAINT k CHECK (a<200)", "ALTER TABLE q1 DROP CONSTRAINT k", "SELECT * FROM q1 WHERE a>=200 LIMIT 3", "q1", "DELETE FROM q1 WHERE a>=200"),
    ("CREATE INDEX qa ON q0(a)", "DROP INDEX qa", None, "q0", None),
    ("ALTER TABLE q ADD d int NOT NULL DEFAULT 7", "ALTER TABLE q DROP d", "SELECT * FROM q WHERE d IS DISTINCT FROM 7 LIMIT 3", "q", None),
    ("ALTER TABLE kid ADD CONSTRAINT k CHECK (a<200)", "ALTER TABLE kid DROP CONSTRAINT k", "SELECT * FROM kid WHERE a>=200 LIMIT 3", "kid", "DELETE FROM kid WHERE a>=200"),
    ("ALTER TABLE q DETACH PARTITION q0; TRUNCATE q0; ALTER TABLE q ATTACH PARTITION q0 FOR VALUES FROM (0) TO (50)", "SELECT 1", "SELECT * FROM q0 WHERE id>=50", "q0", None)]
TWO = r"""CREATE TABLE m(id int, a int, b text) PARTITION BY RANGE (id); CREATE TABLE m0 PARTITION OF m FOR VALUES FROM (0) TO (10) PARTITION BY RANGE (id); CREATE TABLE m00 PARTITION OF m0 FOR VALUES FROM (0) TO (7);
CREATE TABLE m01 PARTITION OF m0 FOR VALUES FROM (7) TO (10); CREATE TABLE m0d PARTITION OF m0 DEFAULT; CREATE TABLE m1 PARTITION OF m FOR VALUES FROM (10) TO (20); CREATE INDEX ON m(a);
CREATE DOMAIN d AS int; CREATE TABLE u(v d); CREATE FUNCTION ins(i int, x int) RETURNS void LANGUAGE sql AS 'INSERT INTO m VALUES (i, x)'"""


def errors(r):
    return ["no answer"] if r is None else [x for x in r if x.startswith("ERR")]


class Run:
    def __init__(s, port, seed, secs):
        s.port, s.seed, s.db, s.end = port, seed, f"wr_{port}", time.time() + secs
        s.cnt, s.bad, s.lock = collections.Counter(), [], threading.Lock()
        c = Conn(port)
        c.q(f"DROP DATABASE IF EXISTS {s.db} WITH (FORCE)", 60)
        c.q(f"CREATE DATABASE {s.db}", 60)
        c.close()
        s.c = Conn(port, s.db)

    def over(s):
        return time.time() > s.end or len(s.bad) >= 5

    def note(s, what, sql, got):
        with s.lock:
            s.bad.append(dict(bucket="hang" if what == "stuck" else "damage", what=what, sql=sql, got=str(got)[:1500]))

    def setup(s, text):
        r = s.c.q(text, 60)
        assert not errors(r), r

    def writer(s, k, prepared, statement):
        R, c = random.Random(f"{s.seed}-{k}"), Conn(s.port, s.db)
        for q in ["SET deadlock_timeout = '100ms'", *prepared]:
            c.q(q)
        while not s.over():
            iso, qs = "", [statement(R)]
            if R.random() < .4:
                iso = R.choice(["", "", " ISOLATION LEVEL REPEATABLE READ", " ISOLATION LEVEL SERIALIZABLE"])
                qs = ["BEGIN" + iso, *(statement(R) for _ in range(R.randint(1, 3))), "COMMIT"]
            for q in qs:
                r = c.q(q, 40)
                if r is None:
                    s.note("stuck", q, Conn(s.port, s.db).q("SELECT pid, wait_event_type, wait_event, pg_blocking_pids(pid), left(query, 200) FROM pg_stat_activity WHERE state = 'active'"))
                    return
                e = errors(r)
                with s.lock:
                    s.cnt["queries"] += 1
                    if e:
                        s.cnt[e[0][4:9]] += 1
                if e:
                    # At READ COMMITTED nothing fails to serialize, but for a row that moved to another partition.
                    if e[0][4:6] in ("XX", "58", "42") or "closed" in e[0] or e[0][4:9] == "40001" and not iso and "moved to another partition" not in e[0]:
                        s.note("error", q, e)
                    if len(qs) > 1:
                        c.q("ROLLBACK")
                    break

    def run(s, *work):
        def guarded(f, *a):
            try:
                f(*a)
            except Exception as x:
                s.note("client", "", repr(x))

        ts = [threading.Thread(target=guarded, args=w) for w in work]
        for t in ts:
            t.start()
        for t in ts:
            t.join()

    # -- constraints, indexes, columns
    def one_statement(s, R):
        v, i, j = R.randrange(400), R.randrange(1, 3000), R.randrange(100)
        return R.choice([
            f"INSERT INTO t(a,b) VALUES ({v},'i')", f"UPDATE t SET a={v} WHERE id={i}", f"DELETE FROM t WHERE id BETWEEN {i} AND {i + 15}", f"EXECUTE a({v})", f"EXECUTE b({i},{v})", f"EXECUTE d({j},{v})", f"SELECT pl({i},{v})",
            f"SELECT sq({i},{v})", f"COPY t(a,b) FROM STDIN;;{v}\tc\n{v + 1}\tc\n", f"COPY q(id,a,b) FROM STDIN;;{j}\t{v}\tc\n{99 - j}\t{v}\tc\n", f"UPDATE q SET id=99-id, a={v} WHERE id={j}", f"DELETE FROM q WHERE id={j}",
            f"INSERT INTO q VALUES ({j},{v},'i'),({99 - j},{v + 1},'i')", f"UPDATE par SET a={v} WHERE id={j % 20}", f"INSERT INTO t(a,b) VALUES ({v},'oc') ON CONFLICT DO NOTHING",
            f"MERGE INTO t USING (VALUES ({i})) s(i) ON t.id=i WHEN MATCHED THEN UPDATE SET a={v} WHEN NOT MATCHED THEN INSERT (a,b) VALUES ({v},'mg')", f"WITH w AS (INSERT INTO t(a,b) VALUES ({v},'w') RETURNING a) INSERT INTO q SELECT {j}, a, 'w' FROM w"])

    def check(s, rows, t, ddl):
        c = s.c
        c.q("BEGIN")
        if errors(c.q(f"LOCK TABLE {t}", 40)):
            c.q("ROLLBACK")
            return
        if rows:
            r = c.q(rows, 40)
            if r:
                s.note("constraint", ddl, r)
        for l in c.q(f"SELECT indexrelid::regclass, a.attname, indrelid::regclass FROM pg_index JOIN pg_attribute a ON a.attrelid=indrelid AND a.attnum=indkey[0] WHERE indrelid='{t}'::regclass"):
            ix, k, on = l.split("|")
            sums = f"count({k}), sum({k}), sum(hashint8({k})::numeric)"
            c.q("SET LOCAL enable_seqscan=on; SET LOCAL enable_indexscan=off; SET LOCAL enable_bitmapscan=off; SET LOCAL enable_indexonlyscan=off")
            a = c.q(f"SELECT {sums} FROM ONLY {on} WHERE {k}>=0", 40)
            c.q("SET LOCAL enable_seqscan=off; SET LOCAL enable_indexscan=on; SET LOCAL enable_indexonlyscan=on")
            b = c.q(f"SELECT {sums} FROM (SELECT {k} FROM ONLY {on} WHERE {k}>=0 ORDER BY {k}) z", 40)
            if a != b:
                s.note("index", ddl, (ix, a, b))
        c.q("ROLLBACK")

    def changes(s):
        R = random.Random(s.seed)
        s.c.q("SET deadlock_timeout = '100ms'")
        while not s.over():
            ddl, undo, rows, t, room = R.choice(CHANGES)
            s.c.q("BEGIN")
            s.c.q(f"LOCK TABLE {t}", 40)
            if room:
                s.c.q(room, 40)
            r = [errors(s.c.q(q, 40)) for q in ddl.split("; ")]
            s.c.q("COMMIT", 40)
            if any(r):
                s.cnt["ddl-errors"] += 1
                continue
            s.cnt["ddl"] += 1
            time.sleep(R.random() * .12)
            s.check(rows, t, ddl)
            s.c.q(undo, 40)

    # -- partitions, a domain
    def two_statement(s, R):
        x = R.randrange(10 ** 6)
        return R.choice([f"INSERT INTO m VALUES ({R.randrange(20)},{x})", f"INSERT INTO m VALUES (5,{x}),(8,{x}),(15,{x})", f"COPY m(id,a) FROM STDIN;;5\t{x}\n3\t{x}\n", "UPDATE m SET id = 5 WHERE id = 15 AND a = (SELECT min(a) FROM m1)", f"EXECUTE p(4,{x})",
                         f"SELECT ins(6,{x})", f"INSERT INTO u VALUES ({R.choice([5, 99])})", f"DELETE FROM m WHERE id = 15 AND a % 7 = {R.randrange(7)}"])

    def partitions(s):
        c, n, attach = s.c, 0, "ALTER TABLE m0 ATTACH PARTITION m00 FOR VALUES FROM (0) TO (7)"
        while not s.over():
            n += 1
            c.q("BEGIN")
            if errors(c.q("ALTER TABLE m0 DETACH PARTITION m00", 40)):
                s.cnt["ddl-errors"] += 1
                c.q("ROLLBACK")
                continue
            time.sleep(.003)
            c.q("COMMIT")
            a = c.q("SELECT count(*) FROM m00")
            time.sleep(.004)
            b = c.q("SELECT count(*) FROM m00")
            if a != b:
                s.note("a row in a detached table", "ALTER TABLE m0 DETACH PARTITION m00", (a, b))
            make = "SELECT 1"
            if n % 3 == 0:
                c.q("DROP TABLE m00")
                make = "CREATE TABLE m00(b text, id int, a int)"
            for _ in range(20):
                r = [e for q in ("BEGIN", "LOCK TABLE m0", make, "INSERT INTO m00(id,a,b) SELECT id,a,b FROM m0d", "DELETE FROM m0d", attach, "CREATE INDEX IF NOT EXISTS m00_a ON m00(a)") for e in errors(c.q(q, 40))]
                c.q("ROLLBACK" if r else "COMMIT")
                if not r:
                    break
                s.cnt["ddl-errors"] += 1
            time.sleep(.004)
            c.q("BEGIN")
            c.q("LOCK TABLE m0", 40)
            r = c.q("SELECT id, a FROM m0d WHERE id >= 0 AND id < 7 LIMIT 3")
            if r and not errors(c.q("SELECT 'm00'::regclass")) and c.q("SELECT 1 FROM pg_inherits WHERE inhrelid = 'm00'::regclass"):
                s.note("a row in the default that m00 takes", attach, r)
            c.q("COMMIT")
            s.cnt["ddl"] += 1

    def domain(s):
        c = Conn(s.port, s.db)
        while not s.over():
            c.q("DELETE FROM u WHERE v > 50", 40)
            if errors(c.q("ALTER DOMAIN d ADD CONSTRAINT ck CHECK (VALUE < 50)", 40)):
                s.cnt["ddl-errors"] += 1
                continue
            s.cnt["ddl"] += 1
            time.sleep(.004)
            r = c.q("SELECT v FROM u WHERE v > 50 LIMIT 3", 40)
            if r:
                s.note("a row the domain forbids", "ALTER DOMAIN d ADD CONSTRAINT ck CHECK (VALUE < 50)", r)
            c.q("ALTER DOMAIN d DROP CONSTRAINT ck", 40)

    def after(s):
        for t, w in (("m00", "id >= 0 AND id < 7"), ("m01", "id >= 7 AND id < 10"), ("m1", "id >= 10 AND id < 20")):
            r = s.c.q(f"SELECT id, a FROM {t} WHERE NOT ({w}) LIMIT 3", 60)
            if r and not errors(r):
                s.note("a row outside its partition", t, r)
            a = s.c.q(f"SELECT count(*), sum(a) FROM {t}", 60)
            s.c.q("SET enable_seqscan=off; SET enable_bitmapscan=off")
            b = s.c.q(f"SELECT count(*), sum(a) FROM (SELECT a FROM {t} WHERE a >= 0 ORDER BY a) x", 60)
            s.c.q("RESET ALL")
            if a != b:
                s.note("index", t, (a, b))


def main(port, seed, secs, path):
    s = Run(port, seed, secs)
    if seed % 2:
        s.setup(ONE)
        s.run(*[(s.writer, k, ONE_PREPARED, s.one_statement) for k in range(5)], (s.changes,))
    else:
        s.setup(TWO)
        s.run(*[(s.writer, k, ["PREPARE p(int,int) AS INSERT INTO m VALUES ($1,$2)", "SET lock_timeout = '5s'"], s.two_statement) for k in range(6)], (s.partitions,), (s.domain,))
        if not any(b["bucket"] == "hang" for b in s.bad):
            s.after()
    with open(path, "a") as f:
        f.writelines(json.dumps(b) + "\n" for b in s.bad)
    print(json.dumps(dict(area="writers", counts=s.cnt)))
