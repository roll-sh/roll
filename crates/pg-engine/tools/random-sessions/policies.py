#!/usr/bin/env python3
"""Which row security policies apply to which statement (area `policies`; agent 365's matrix): policies.py <engine port> <out.jsonl> [<filter>]

Not random: every statement kind under every set of policies, on plain, partitioned and inherited tables and through views, for the
owner, others, BYPASSRLS and FORCE, about 84,000 statements. Every policy has a bit of column f for USING and one for WITH CHECK. The rows of
the table have all bits but one, so what a statement does to each row, and to a new row without one bit, shows the policies it is
under. The state after it, rows and messages are compared. 18.6 answers on port RANDOM_QUERIES_PG. <filter>: a part of
<kind>/<role>/<to>/<row_security off>/<policies>."""
import collections, json, os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "random-queries"))
from pgc import Conn, Gone

CMD = ["ALL", "SELECT", "INSERT", "UPDATE", "DELETE"]
ROLES = "rq_t rq_w rq_o rq_b".split()
SETUP = [f"DO $$ BEGIN CREATE ROLE {r}; EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$" for r in ROLES] + ["ALTER ROLE rq_b BYPASSRLS"]

def policies(cfg):
    """[(name, kind, cmd, using?, check?)] with bits: the i-th policy's USING is bit 2i, CHECK bit 2i+1"""
    out = []
    for i, (kind, cmd, u, c) in enumerate(cfg):
        body = (f" USING ((f >> {2*i}) & 1 = 1)" if u else "") + (f" WITH CHECK ((f >> {2*i+1}) & 1 = 1)" if c else "")
        out.append(f"CREATE POLICY p{i}_{kind[0].lower()}_{cmd.lower()} ON {{t}} AS {kind} FOR {cmd} TO {{to}}{body}")
    return out
P, R = "PERMISSIVE", "RESTRICTIVE"
def pol(kind, cmd, both=True): return (kind, cmd, cmd != "INSERT", both and cmd not in ("SELECT", "DELETE") or cmd == "INSERT")
CFG = {"none": [], "all": [pol(P, "ALL")], "all_using": [(P, "ALL", 1, 0)], "all_check": [(P, "ALL", 0, 1)], "each": [pol(P, c) for c in CMD[1:]], "each_using": [pol(P, c, False) for c in CMD[1:]],
       "all_restr": [pol(P, "ALL"), pol(R, "ALL")], "each_restr": [pol(P, c) for c in CMD[1:]] + [pol(R, c) for c in CMD[1:]], "all_each_restr": [pol(P, "ALL")] + [pol(R, c) for c in CMD[1:]],
       "restr_only": [pol(R, c) for c in CMD[1:]], "restr_using": [pol(P, "ALL")] + [pol(R, c, False) for c in CMD], "two": [pol(P, "SELECT"), pol(P, "SELECT"), pol(P, "UPDATE"), pol(P, "ALL")]}
for c in CMD[1:]: CFG["no_" + c.lower()] = [pol(P, x) for x in CMD[1:] if x != c]

def ddl(cfg, kind, to):
    ps = CFG[cfg]; bits = max(1, 2 * len(ps)); full = (1 << bits) - 1
    o = ["DROP SCHEMA IF EXISTS m CASCADE", "CREATE SCHEMA m", "GRANT ALL ON SCHEMA m TO PUBLIC", "SET search_path = m"]
    part = {"part": " PARTITION BY LIST (id)", "leaf": " PARTITION BY LIST (id)"}.get(kind, "")
    o.append(f"CREATE TABLE t (id int PRIMARY KEY, f int, v int){part}")
    if part: o += ["CREATE TABLE t1 PARTITION OF t FOR VALUES IN (" + ", ".join(map(str, range(0, 50, 2))) + ")", "CREATE TABLE t2 PARTITION OF t DEFAULT"]
    if kind in ("inh", "child"): o.append("CREATE TABLE t1 () INHERITS (t)")
    o.append("ALTER TABLE t OWNER TO rq_t")
    if part or kind in ("inh", "child"): o.append("ALTER TABLE t1 OWNER TO rq_t")
    rows = [(k, full & ~(1 << k) if k < bits else full) for k in range(bits + 1)]
    if kind in ("inh", "child"):
        o.append("INSERT INTO t VALUES " + ", ".join(f"({k}, {f}, 0)" for k, f in rows if k % 2)) if len(rows) > 1 else None
        o.append("INSERT INTO t1 VALUES " + ", ".join(f"({k}, {f}, 0)" for k, f in rows if k % 2 == 0))
    else: o.append("INSERT INTO t VALUES " + ", ".join(f"({k}, {f}, 0)" for k, f in rows))
    tgt = {"leaf": "t1", "child": "t1"}.get(kind, "t")
    for q in policies(ps): o.append(q.format(t="t", to=to))
    o.append("ALTER TABLE t ENABLE ROW LEVEL SECURITY")
    if kind == "leafpol": pass
    o.append("GRANT ALL ON ALL TABLES IN SCHEMA m TO PUBLIC")
    name = tgt
    if kind.startswith("view"):
        opt = " WITH (security_invoker)" if "inv" in kind else ""
        o += [f"CREATE VIEW w{opt} AS SELECT f, v, id FROM t", f"ALTER VIEW w OWNER TO {'rq_b' if 'byp' in kind else 'rq_o'}", "GRANT ALL ON w TO PUBLIC"]; name = "w"
        if "two" in kind: o += ["CREATE VIEW ww WITH (security_invoker) AS SELECT id, v, f FROM w", "ALTER VIEW ww OWNER TO rq_t", "GRANT ALL ON ww TO PUBLIC"]; name = "ww"
    o += ["CREATE TABLE s (i int)", "INSERT INTO s VALUES (1)", "GRANT ALL ON s TO PUBLIC"]
    return o, name, bits, full

def statements(t, bits, full):
    """(label, sql): over the rows there, and with new rows y without bit k"""
    for how in ("", " FOR UPDATE", " FOR NO KEY UPDATE", " FOR SHARE", " FOR KEY SHARE"): yield "select" + how, f"SELECT id FROM {t} ORDER BY 1{how}"
    yield "count", f"SELECT count(*) FROM {t}"
    yield "exists", f"SELECT EXISTS (SELECT FROM {t} WHERE v = 0), (SELECT max(id) FROM {t} WHERE v = 0)"
    yield "delete", f"DELETE FROM {t}"
    yield "delete where", f"DELETE FROM {t} WHERE v = 0"
    yield "delete returning const", f"DELETE FROM {t} RETURNING 1"
    yield "delete returning", f"DELETE FROM {t} RETURNING id"
    yield "delete using", f"DELETE FROM {t} USING s"
    yield "update self", f"UPDATE {t} SET v = 1"
    yield "update self where", f"UPDATE {t} SET v = 1 WHERE id >= 0"
    yield "update reads", f"UPDATE {t} SET v = v + 1"
    yield "update returning const", f"UPDATE {t} SET v = 1 RETURNING 1"
    yield "update returning", f"UPDATE {t} SET v = 1 RETURNING id"
    for a in ("0", str(bits)): yield "update from self "+a, f"UPDATE {t} SET v = 1 FROM {t} x WHERE x.id = {a}"; yield "delete using self "+a, f"DELETE FROM {t} USING {t} x WHERE x.id = {a}"; yield "merge using self "+a, f"MERGE INTO {t} USING {t} x ON x.id = {a} WHEN MATCHED THEN UPDATE SET v = 4"; yield "merge del self "+a, f"MERGE INTO {t} USING {t} x ON x.id = {a} WHEN MATCHED THEN DELETE"
    yield "merge nothing", f"MERGE INTO {t} USING s ON true WHEN MATCHED THEN DO NOTHING"
    yield "merge delete", f"MERGE INTO {t} USING s ON true WHEN MATCHED THEN DELETE"
    yield "merge update const", f"MERGE INTO {t} USING s ON true WHEN MATCHED THEN UPDATE SET v = 1"
    yield "merge update const ret", f"MERGE INTO {t} USING s ON true WHEN MATCHED THEN UPDATE SET v = 1 RETURNING merge_action()"
    yield "merge update ret old", f"MERGE INTO {t} USING s ON true WHEN MATCHED THEN UPDATE SET v = 1 RETURNING old.v"
    yield "merge when reads", f"MERGE INTO {t} USING s ON true WHEN MATCHED AND {t}.v = 0 THEN DELETE"
    yield "merge source const", f"MERGE INTO {t} USING s ON false WHEN NOT MATCHED BY SOURCE THEN UPDATE SET v = 1"
    yield "merge source const del", f"MERGE INTO {t} USING s ON false WHEN NOT MATCHED BY SOURCE THEN DELETE"
    yield "merge insert const", f"MERGE INTO {t} USING s ON false WHEN NOT MATCHED THEN INSERT (id, f) VALUES (99, {full})"
    yield "update ret old", f"UPDATE {t} SET v = 1 RETURNING old.v"
    yield "delete ret whole", f"DELETE FROM {t} x RETURNING x"
    yield "delete ret star", f"DELETE FROM {t} RETURNING *"
    yield "delete ctid", f"DELETE FROM {t} WHERE xmin IS NOT NULL"
    yield "delete sub", f"DELETE FROM {t} WHERE EXISTS (SELECT FROM s WHERE i > {t}.v)"
    yield "copy to", f"COPY {t} TO STDOUT"
    yield "current of", f"DECLARE c CURSOR FOR SELECT id FROM {t}; FETCH 1 FROM c; UPDATE {t} SET v = 5 WHERE CURRENT OF c"
    yield "sub update", f"WITH q AS (UPDATE {t} SET v = 2 RETURNING id) SELECT count(*) FROM q"
    yield "select lock sub", f"SELECT i FROM s WHERE EXISTS (SELECT 1 FROM {t} FOR UPDATE)"
    for k in range(bits + 1):
        y = full & ~(1 << k) if k < bits else full; e = bits  # (row `bits` has every bit)
        yield f"insert y{k}", f"INSERT INTO {t} (id, f) VALUES (99, {y})"
        yield f"insert ret const y{k}", f"INSERT INTO {t} (id, f) VALUES (99, {y}) RETURNING 1"
        yield f"insert ret y{k}", f"INSERT INTO {t} (id, f) VALUES (99, {y}) RETURNING id"
        yield f"insert select self y{k}", f"INSERT INTO {t} (id, f) SELECT id + 100, {y} FROM {t}"
        yield f"insert select self ret const y{k}", f"INSERT INTO {t} (id, f) SELECT id + 100, {y} FROM {t} RETURNING 1"
        yield f"nothing y{k}", f"INSERT INTO {t} (id, f) VALUES (99, {y}) ON CONFLICT DO NOTHING"
        yield f"nothing (id) y{k}", f"INSERT INTO {t} (id, f) VALUES (99, {y}) ON CONFLICT (id) DO NOTHING"
        yield f"nothing hit x{k}", f"INSERT INTO {t} (id, f) VALUES ({k}, {full}) ON CONFLICT DO NOTHING"
        yield f"nothing (id) hit x{k}", f"INSERT INTO {t} (id, f) VALUES ({k}, {full}) ON CONFLICT (id) DO NOTHING RETURNING id"
        yield f"nothing hit y{k}", f"INSERT INTO {t} (id, f) VALUES ({e}, {y}) ON CONFLICT (id) DO NOTHING"
        yield f"doupdate new y{k}", f"INSERT INTO {t} (id, f) VALUES (99, {y}) ON CONFLICT (id) DO UPDATE SET v = 7"
        yield f"doupdate hit x{k}", f"INSERT INTO {t} (id, f) VALUES ({k}, {full}) ON CONFLICT (id) DO UPDATE SET v = 7"
        yield f"doupdate hit x{k} set", f"INSERT INTO {t} (id, f) VALUES ({k}, {full}) ON CONFLICT (id) DO UPDATE SET f = {full} RETURNING id"
        yield f"doupdate hit y{k}", f"INSERT INTO {t} (id, f) VALUES ({e}, {y}) ON CONFLICT (id) DO UPDATE SET v = 7"
        yield f"doupdate set y{k}", f"INSERT INTO {t} (id, f) VALUES ({e}, {full}) ON CONFLICT (id) DO UPDATE SET f = {y}"
        yield f"doupdate false x{k}", f"INSERT INTO {t} (id, f) VALUES ({k}, {full}) ON CONFLICT (id) DO UPDATE SET v = 7 WHERE false"
        yield f"update x{k}", f"UPDATE {t} SET f = {full} WHERE id = {k}"
        yield f"update y{k}", f"UPDATE {t} SET f = {y} WHERE id = {e}"
        yield f"update const y{k}", f"UPDATE {t} SET f = {y}"
        yield f"update ret y{k}", f"UPDATE {t} SET f = {y} RETURNING 1"
        yield f"merge update x{k}", f"MERGE INTO {t} USING s ON {t}.id = {k} WHEN MATCHED THEN UPDATE SET f = {full}"
        yield f"merge update y{k}", f"MERGE INTO {t} USING s ON {t}.id = {e} WHEN MATCHED THEN UPDATE SET f = {y}"
        yield f"merge delete x{k}", f"MERGE INTO {t} USING s ON {t}.id = {k} WHEN MATCHED THEN DELETE RETURNING merge_action()"
        yield f"merge nothing x{k}", f"MERGE INTO {t} USING s ON {t}.id = {k} WHEN MATCHED THEN DO NOTHING WHEN NOT MATCHED THEN INSERT (id, f) VALUES (98, {full})"
        yield f"merge insert y{k}", f"MERGE INTO {t} USING s ON {t}.id = 77 WHEN NOT MATCHED THEN INSERT (id, f) VALUES (99, {y})"
        yield f"merge insert ret y{k}", f"MERGE INTO {t} USING s ON {t}.id = 77 WHEN NOT MATCHED THEN INSERT (id, f) VALUES (99, {y}) RETURNING merge_action(), {t}.id"
        yield f"merge source y{k}", f"MERGE INTO {t} USING s ON {t}.id = 77 WHEN NOT MATCHED BY SOURCE AND {t}.id = {e} THEN UPDATE SET f = {y}"
        yield f"merge two x{k}", f"MERGE INTO {t} USING s ON true WHEN MATCHED AND {t}.id = {k} THEN UPDATE SET v = 3 WHEN MATCHED AND {t}.id = {e} THEN DELETE"

def message(role, sql, off):
    return f"BEGIN; SET LOCAL ROLE {role}; {'SET LOCAL row_security = off; ' if off else ''}{sql}; RESET ROLE; SELECT tableoid::regclass, * FROM m.t ORDER BY id, f, v; ROLLBACK"


def ask(c, m):
    """(sqlstate, message) or [(tag, rows)]"""
    r = c.simple(m)
    e = next(((x[2], x[3]) for x in r if x[2]), None)
    if e:
        c.simple("ROLLBACK")
    return e or [(x[0], x[1]) for x in r]


# (table or view, who asks, who the policies are for, row_security off)
RUNS = [("plain", "rq_w", "PUBLIC", 0), ("part", "rq_w", "PUBLIC", 0), ("leaf", "rq_w", "PUBLIC", 0), ("inh", "rq_w", "PUBLIC", 0), ("child", "rq_w", "PUBLIC", 0), ("view", "rq_w", "PUBLIC", 0), ("view", "rq_w", "rq_o", 0), ("view", "rq_w", "rq_w", 0), ("view inv", "rq_w", "rq_w", 0), ("view inv", "rq_w", "rq_o", 0),
        ("view byp", "rq_w", "PUBLIC", 0), ("view", "rq_b", "PUBLIC", 0), ("view two", "rq_w", "rq_o", 0), ("view two", "rq_w", "rq_t", 0), ("view", "rq_t", "PUBLIC", 0), ("plain", "rq_t", "PUBLIC", 0), ("plain force", "rq_t", "PUBLIC", 0), ("plain force", "rq_b", "PUBLIC", 0), ("view force", "rq_t", "PUBLIC", 0), ("plain", "rq_b", "PUBLIC", 0), ("plain", "postgres", "PUBLIC", 0), ("plain", "rq_w", "rq_o", 0),
        ("plain", "rq_w", "PUBLIC", 1), ("plain", "rq_t", "PUBLIC", 1), ("plain force", "rq_t", "PUBLIC", 1), ("plain", "rq_b", "PUBLIC", 1), ("view", "rq_w", "PUBLIC", 1), ("view byp", "rq_w", "PUBLIC", 1)]
FEW = {"all", "each_restr", "no_select", "restr_using"}  # (The sets of policies the less telling runs are made with.)


def connect(port):
    a = Conn(port, timeout=60)
    db = f"policies_{sys.argv[1]}"
    a.simple(f"DROP DATABASE IF EXISTS {db} WITH (FORCE)")
    r = a.simple(f"CREATE DATABASE {db}")
    assert not r[0][2], r
    a.close()
    c = Conn(port, db, timeout=60)
    for q in SETUP:
        c.simple(q)
    c.simple("SET client_min_messages = error")
    return c


def main():
    if len(sys.argv) < 3 or not os.environ.get("RANDOM_QUERIES_PG"):
        sys.exit(__doc__)
    port, only = int(sys.argv[1]), sys.argv[3] if len(sys.argv) > 3 else ""
    A, B = connect(int(os.environ["RANDOM_QUERIES_PG"])), connect(port)
    n, kinds = collections.Counter(), collections.Counter()
    with open(sys.argv[2], "a") as out:
        for kind, role, to, off in RUNS:
            for cfg in CFG:
                where = f"{kind}/{role}/{to}/{off}/{cfg}"
                if (kind, role, to, off) != RUNS[0] and cfg not in FEW and role != "rq_w" or only not in where:
                    continue
                o, name, bits, full = ddl(cfg, kind.replace(" force", ""), to)
                o = [q for q in o if q] + ["ALTER TABLE t FORCE ROW LEVEL SECURITY"] * ("force" in kind)
                for q in o:
                    for c in (A, B):
                        r = c.simple(q)
                        assert not r[-1][2], (port, q, r)
                for label, q in statements(name, bits, full):
                    m = message(role, q, off)
                    a = ask(A, m)
                    try:
                        b = ask(B, m)
                    except Gone as x:
                        b = ("GONE", str(x))
                    n["queries"] += 1
                    n["pg-errors"] += isinstance(a, tuple)
                    n["compared"] += isinstance(a, list)
                    if a == b:
                        continue
                    if a and b and isinstance(a, list) and isinstance(b, list) and [(t, sorted(r)) for t, r in a] == [(t, sorted(r)) for t, r in b]:
                        n["order"] += 1  # (No order is asked for.)
                        continue
                    k = "crash" if b[0] == "GONE" else "error" if isinstance(a, tuple) or isinstance(b, tuple) else "rows"
                    n[k] += 1
                    kinds[label.split(" y")[0].split(" x")[0]] += 1
                    if kinds[label.split(" y")[0].split(" x")[0]] <= 3:  # (Three of a statement kind say it.)
                        flat = lambda x: [x[0], [], x[1], 0] if isinstance(x, tuple) else [None, (rs := [r for _, l in x for r in l])[:40], "", len(rs)]
                        out.write(json.dumps(dict(bucket=k, area="policies", seed=where, i=label, sql=q, ddl=SETUP + o, history=[m], ordered=False, want=flat(a), got=flat(b))) + "\n")
                        out.flush()
                    if k == "crash":
                        print(json.dumps(dict(area="policies", counts=n)))
                        return
    for c in (A, B):
        c.simple("RESET ALL")
    print(json.dumps(dict(area="policies", counts=n, tags=kinds)))


if __name__ == "__main__":
    main()
