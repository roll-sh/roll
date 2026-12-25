#!/usr/bin/env python3
"""What the generators make: the plan nodes, join kinds, statement kinds, types, functions and operators 18.6 sees in them.

    coverage.py <18.6's port> <seconds an area> [<area>..]

Plans are 18.6's own under each query's random settings. Printed: every node with how often it came, then what never came.
"""
import collections, importlib.util, json, os, random, re, sys, time

TOOLS = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.dont_write_bytecode = True
os.environ["RANDOM_QUERIES_PG"] = sys.argv[1] if len(sys.argv) > 1 else "0"
sys.path[:0] = [TOOLS + "/random-queries", TOOLS + "/random-sessions"]
import gen, kept, run
from pgc import Conn, Gone

NODES = """Result|ProjectSet|Append|Merge Append|Recursive Union|BitmapAnd|BitmapOr|Nested Loop|Merge Join|Hash Join|Seq Scan|Sample Scan|Gather|Gather Merge|Index Scan|Index Scan Backward|Index Only Scan|Bitmap Index Scan
Bitmap Heap Scan|Tid Scan|Tid Range Scan|Subquery Scan|Function Scan|Table Function Scan|Values Scan|CTE Scan|Named Tuplestore Scan|WorkTable Scan|Foreign Scan|Materialize|Memoize|Sort|Incremental Sort|Group|Aggregate|GroupAggregate
HashAggregate|MixedAggregate|WindowAgg|Unique|SetOp|HashSetOp|LockRows|Limit|Hash|Insert|Update|Delete|Merge|Parallel Seq Scan|Parallel Index Scan|Parallel Index Only Scan|Parallel Bitmap Heap Scan|Parallel Append|Parallel Hash|Parallel Hash Join
Partial Aggregate|Partial HashAggregate|Partial GroupAggregate|Finalize Aggregate|Finalize HashAggregate|Finalize GroupAggregate""".replace("\n", "|").split("|")
JOINS = [f"{j} {k} Join".replace("Nested Loop Left Join", "") for j in ("Hash", "Merge", "Nested Loop") for k in ("Left", "Right", "Full", "Semi", "Anti", "Right Semi", "Right Anti")]
KINDS = ["SELECT", "INSERT", "UPDATE", "DELETE", "MERGE", "VALUES", "TABLE", "COPY", "CREATE TABLE AS", "CREATE TABLE", "CREATE INDEX", "CREATE VIEW", "CREATE MATERIALIZED VIEW", "REFRESH", "ALTER TABLE", "CREATE SEQUENCE", "CREATE TYPE", "CREATE DOMAIN", "CREATE FUNCTION",
         "CREATE PROCEDURE", "CALL", "CREATE TRIGGER", "CREATE RULE", "CREATE POLICY", "CREATE STATISTICS", "CREATE AGGREGATE", "CREATE OPERATOR", "CREATE CAST", "CREATE COLLATION", "CREATE SCHEMA", "CREATE EXTENSION", "TRUNCATE", "CLUSTER", "VACUUM", "ANALYZE", "REINDEX", "COMMENT",
         "GRANT", "REVOKE", "DECLARE", "FETCH", "MOVE", "PREPARE", "EXECUTE", "DO", "LOCK", "LISTEN", "NOTIFY", "SAVEPOINT", "PREPARE TRANSACTION", "SET", "EXPLAIN"]
CLAUSES = {"GROUPING SETS": r"GROUPING SETS|ROLLUP|CUBE", "FILTER": r"FILTER \(WHERE", "WITHIN GROUP": "WITHIN GROUP", "aggregate ORDER BY": r"\w+\([^()]* ORDER BY", "DISTINCT aggregate": r"\w+\(DISTINCT", "window RANGE offset": r"RANGE BETWEEN \S+ PRECEDING", "GROUPS frame": "GROUPS BETWEEN",
           "EXCLUDE": r"EXCLUDE (CURRENT|TIES|GROUP)", "TABLESAMPLE": "TABLESAMPLE", "FOR UPDATE": "FOR (NO KEY )?UPDATE", "SKIP LOCKED": "SKIP LOCKED", "WITH TIES": "WITH TIES", "ON CONFLICT": "ON CONFLICT", "RETURNING": "RETURNING", "SEARCH / CYCLE": r"SEARCH (DEPTH|BREADTH)|CYCLE",
           "JSON_TABLE": "JSON_TABLE", "XMLTABLE": "XMLTABLE", "WITH ORDINALITY": "WITH ORDINALITY", "ROWS FROM": "ROWS FROM", "generated column": "GENERATED ALWAYS AS", "identity": "AS IDENTITY", "OVERLAPS": "OVERLAPS", "SIMILAR TO": "SIMILAR TO", "LIKE": r"I?LIKE", "regex": r" !?~\*? ", "CASE": "CASE"}


def texts(area, end):
    """(setup of a database or None where it goes on, settings, statement)"""
    if area in ("joins", "wide"):
        s = importlib.util.spec_from_file_location("random_joins", TOOLS + "/random-joins.py")
        m = importlib.util.module_from_spec(s)
        s.loader.exec_module(m)
        qs, _ = m.script(int(time.time()), 2500, area)
        ddl = m.schema() + (m.wide_schema() if area == "wide" else [])
        for st, q, _ in qs:
            q, _, bind = q.rstrip(";").partition(" \\bind ")
            for k, v in enumerate(bind.rsplit(" \\g", 1)[0].split(), 1):
                q = q.replace(f"${k}", v)
            yield ddl, " ".join(st), q
        return
    seed = int(time.time())
    while time.time() < end:
        r = random.Random(f"{area}-{seed}")
        seed += 1
        if area == "kept":
            ddl = kept.schema(r)
            for _ in range(60):
                kind, msgs, _ = kept.session(r)
                for m in msgs if kind == "simple" else msgs[:1]:
                    yield ddl, "", m
            continue
        kind = run.KINDS.get(area, gen)
        sc = kind.Schema(r)
        ddl, g = sc.ddl(), kind.G(r, sc)
        for _ in range(200):
            q = g.query(area)
            yield ddl, "; ".join(gen.settings(r)), q.render(0)


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    port, secs = int(sys.argv[1]), float(sys.argv[2])
    nodes, joins, kinds, clauses, types, calls, per = (collections.Counter() for _ in range(7))
    for area in sys.argv[3:] or ["classes", "constructs", "dml", "passed", "nested", "ctes", "kept", "joins", "wide", "ddl", "beside"]:
        end, now, c = time.time() + secs, None, None
        if area in ("ddl", "beside"):
            import statements
            for l in statements.BY.values():
                for q in (y for x in l.values() for z in x for y in z.split("; ")):
                    kinds.update(k for k in KINDS if q.startswith(k))
                    clauses.update(k for k, x in CLAUSES.items() if re.search(x, q))
            continue
        for ddl, st, q in texts(area, end):
            if time.time() > end:
                break
            if ddl is not now:
                if c:
                    c.close()
                a = Conn(port)
                a.simple("DROP DATABASE IF EXISTS cover WITH (FORCE)"), a.simple("CREATE DATABASE cover")
                a.close()
                c, now = Conn(port, "cover"), ddl
                for x in ddl:
                    c.simple(x)
                    kinds.update(k for k in KINDS if x.startswith(k))
                    clauses.update(k for k, y in CLAUSES.items() if re.search(y, x))
                for x in c.simple("SELECT DISTINCT format_type(atttypid, NULL) FROM pg_attribute JOIN pg_class c ON c.oid = attrelid WHERE relnamespace = 'public'::regnamespace AND attnum > 0")[0][1]:
                    types[x[0]] += 1
            kinds.update(k for k in KINDS if re.search(rf"(^|; |\()(WITH .*?\) )?{k}\b", q))
            clauses.update(k for k, y in CLAUSES.items() if re.search(y, q))
            calls.update(set(re.findall(r"\b([a-z_]\w*)\(", q)))
            per[area] += 1
            c.simple("ROLLBACK")
            c.simple(st or "RESET ALL")
            for part in [q] if not q.startswith(("PREPARE", "BEGIN", "DEALLOCATE")) else [x for x in q.split("; ") if re.match(r"(PREPARE \w+(\(.*?\))? AS )?(SELECT|WITH|INSERT|UPDATE|DELETE|MERGE|\()", x)][:1]:
                r = c.simple("EXPLAIN (COSTS off) " + re.sub(r"^PREPARE \w+(\(.*?\))? AS ", "", part) if "$1" not in part else "EXPLAIN (COSTS off, GENERIC_PLAN) " + re.sub(r"^PREPARE \w+(\(.*?\))? AS ", "", part))
                for x in r[-1][1]:
                    m = re.match(r"\s*(?:->  )?([A-Z][A-Za-z ]*?)(?: (?:on|using) .*|  .*)?$", x[0])
                    if m and ":" not in x[0].split(" on ")[0]:
                        nodes[m[1].strip()] += 1
                        if m[1].endswith("Join"):
                            joins[m[1]] += 1
        if c:
            c.close()
    print("queries", dict(per))
    print("nodes", dict(nodes.most_common()))
    print("types", dict(types.most_common()))
    print("functions", ", ".join(sorted(calls)))
    print("clauses", dict(clauses.most_common()))
    print("statements", dict(kinds.most_common()))
    print("NEVER, nodes:", ", ".join(x for x in NODES + JOINS if x and not nodes[x]))
    print("NEVER, clauses:", ", ".join(x for x in CLAUSES if not clauses[x]))
    print("NEVER, statements:", ", ".join(x for x in KINDS if not kinds[x]))


if __name__ == "__main__":
    main()
