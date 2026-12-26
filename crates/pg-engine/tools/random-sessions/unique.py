"""Eight sessions take and give up a few unique values at once, at every isolation level, some by PREPARE TRANSACTION
(area `unique` of run.py; the engine alone, its rules are the test): no value may ever be held twice, no session may
stay stuck, and after it each index holds what its table does."""
import collections, json, random, threading, time
from conn import Conn

SETUP = """CREATE TABLE t(id int, a int, b int); ALTER TABLE t ADD CONSTRAINT ta UNIQUE (a);
CREATE TABLE d(id int, a int UNIQUE DEFERRABLE INITIALLY DEFERRED);
CREATE TABLE x(id int, a int, EXCLUDE USING btree (a WITH =));
CREATE TABLE p(id int, a int, UNIQUE (a)) PARTITION BY RANGE (a);
CREATE TABLE p0 PARTITION OF p FOR VALUES FROM (0) TO (4); CREATE TABLE p1 PARTITION OF p DEFAULT;
""" + "".join(f"INSERT INTO {t} SELECT g, g FROM generate_series(1, 6) g;" for t in "tdxp")
WAITS = ["SELECT pid, state, wait_event_type, wait_event, pg_blocking_pids(pid), query FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()",
         "SELECT pid, locktype, relation::regclass, transactionid, virtualxid, mode, granted FROM pg_locks WHERE locktype <> 'relation' ORDER BY pid"]


def statement(R, t):
    i, j, v = R.randint(1, 8), R.randint(1, 8), R.randint(1, 8)
    return R.choice([
        [f"UPDATE {t} SET a={v} WHERE id={i}"],
        [f"DELETE FROM {t} WHERE a={v}"],
        [f"INSERT INTO {t}(id,a) VALUES ({i},{v})"],
        [f"UPDATE {t} SET a=a+10 WHERE id={i}", f"UPDATE {t} SET a=a-10 WHERE id={i} AND a>10"],
        [f"DELETE FROM {t} WHERE a={v}", f"INSERT INTO {t}(id,a) VALUES ({j},{v})"],
        [f"INSERT INTO {'t' if t == 'd' else t}(id,a) VALUES ({i},{v}) ON CONFLICT DO NOTHING"]])


def main(port, seed, secs, path, tables="tdxp"):
    db = f"uq_{port}"
    c = Conn(port)
    c.q(f"DROP DATABASE IF EXISTS {db} WITH (FORCE)", 60)
    c.q(f"CREATE DATABASE {db}", 60)
    c.close()
    a = Conn(port, db)
    r = a.q(SETUP)
    assert not any(x.startswith("ERR") for x in r), r
    end, cnt, bad = time.time() + secs, collections.Counter(), []

    def writer(k):
        R, c, n = random.Random(f"{seed}-{k}"), Conn(port, db), 0
        while time.time() < end and not any(b["what"] == "stuck" for b in bad):
            n += 1
            t, gid = R.choice(tables), f"'uq{k}_{n}'"
            q = ["BEGIN ISOLATION LEVEL " + R.choice(["READ COMMITTED", "REPEATABLE READ", "SERIALIZABLE"])] + [y for _ in range(R.randint(1, 3)) for y in statement(R, t)]
            q += [f"PREPARE TRANSACTION {gid}", f"COMMIT PREPARED {gid}"] if R.random() < .2 else ["COMMIT"]
            for s in q:
                cnt["queries"] += 1
                r = c.q(s, 20)
                if r is None:
                    z = Conn(port, db)
                    bad.append(dict(what="stuck", sql=s, waits=[z.q(w) for w in WAITS]))
                    return
                e = [x for x in r if x.startswith("ERR")]
                if e:
                    cnt[e[0][4:9]] += 1
                    if e[0][4:6] in ("XX", "42", "58") or "closed" in e[0]:
                        bad.append(dict(what="error", sql=s, got=e))
                        return
                    c.q("ROLLBACK")
                    break
            else:
                cnt["committed"] += 1

    def watch():
        c = Conn(port, db)
        while time.time() < end:
            for t in tables:
                r = c.q(f"SELECT a, count(*) FROM {t} GROUP BY a HAVING count(*) > 1", 30)
                if r:
                    bad.append(dict(what="held twice", sql=t, got=r))
                    return
            time.sleep(.01)

    ts = [threading.Thread(target=writer, args=(k,)) for k in range(8)] + [threading.Thread(target=watch)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    if not any(b["what"] == "stuck" for b in bad):
        for t in ("t", "d", "x", "p0", "p1"):
            a.q("SET enable_seqscan=off; SET enable_bitmapscan=off")
            i = a.q(f"SELECT a FROM {t} WHERE a>-1 ORDER BY a")
            a.q("RESET ALL; SET enable_indexscan=off; SET enable_indexonlyscan=off; SET enable_bitmapscan=off")
            s = a.q(f"SELECT a FROM {t} WHERE a>-1 ORDER BY a")
            a.q("RESET ALL")
            if i != s or len(set(s)) != len(s):
                bad.append(dict(what="index", sql=t, index=i, table=s))
    with open(path, "a") as f:
        for b in bad[:20]:
            f.write(json.dumps(dict(bucket="hang" if b["what"] == "stuck" else "damage", **b)) + "\n")
    print(json.dumps(dict(area="unique", counts=cnt)))
