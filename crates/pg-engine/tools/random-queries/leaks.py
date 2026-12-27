"""What a user's own condition gets to see (area `leaks`): relations under row-security policies and security barrier
views, read and written with conditions that fail on a hidden row and on no other: by an error of their own (a cast, a
division, a domain, a pattern) or in a function or operator that raises one (`peek`). A row is hidden when its id is over 100.
`told` does so once rq.tell is set, after the indexes on it are made: an index condition may not come before the policy.

18.6 checks a policy first and runs these statements; an error only the engine gives is a leak, and run.py files it as other
rows. The database sets a role that is no superuser, so every way run.py runs a statement is under the policies.
"""
from gen import Query

ROLE = "rq_leaks"
# Conditions on a row r (and an int {b} of another relation) that fail for a hidden row only.
ONE = ["10 / (r.id - 150) IS NOT NULL", "r.id + 2147483547 > 0", "r.n::numeric(3,0) >= 0", "r.n::numeric(3,0) IS NOT NULL", "(ARRAY[r.n])::numeric(3,0)[] IS NOT NULL", "(r.id::rq_le) > 0", "(r.id::rq_le) IS NOT NULL",
       "r.k::smallint > 0", "r.t::int > 0", "'a' ~ r.p", "'ab' LIKE r.l", "(r.j::json ->> 'a') = '1'", "peek(r.id, 1)", "peekv(r.id, 1)", "body(r.id, 1)", "r.id <<~ 5", "r.id <<~ ANY (ARRAY[1, 2])", "r.id <<~ ALL (ARRAY[1, 2])",
       "10 / (r.id - 150) IN (0, 1, -1, 2, 3, 4, 5)", "coalesce(10 / (r.id - 150), 1) < 20", "CASE WHEN r.d >= 0 THEN 10 / (r.id - 150) ELSE 1 END < 20", "CASE r.t::int WHEN 1 THEN false ELSE true END", "(10 / (r.id - 150) < 20 OR r.d < 0)",
       "NOT (r.t::int < 0)", "sqrt(100 - r.id) >= 0", "(SELECT count(*) FROM m WHERE m.id = 10 / (r.id - 150)) >= 0", "NOT EXISTS (SELECT 1 FROM m WHERE m.id = 1000 + 10 / (r.id - 150))", "10 / (r.id - 150) NOT IN (SELECT id + 500 FROM m)",
       "nullif(r.t::int, -1) > 0", "greatest(r.t::int, 1) > 0", "(r.t::int, 1) > (0, 0)", "r.t::int IS DISTINCT FROM -1", "(ARRAY[1, 2, 3])[1 + r.t::int * 0] = 1", "substr('abc', 1, 100 - r.id) IS NOT NULL", "r.x::xml IS NOT NULL",
       "xmlparse(CONTENT r.x) IS NOT NULL", "json_value(r.j::jsonb, '$.a' RETURNING int ERROR ON ERROR) = 1", "(r.t::int)::bigint > 0", "to_date(r.t || '-01-01', 'YYYY-MM-DD') IS NOT NULL"] + ["told(r.id) = 7", "told(r.id) IN (5, 6)", "told(r.id) < 5", "ARRAY[told(r.id)] @> ARRAY[7]", "ARRAY[told(r.id)] && ARRAY[5, 6]", "(told(r.id) = 7 OR told(r.id) = 9)",
       "(told(r.id), r.d) < (6, 0)", "(ARRAY[told(r.id)] @> ARRAY[7] OR r.id = 3)", "told(r.id) BETWEEN 3 AND 8", "told(r.id) IS NOT NULL"] * 2
TWO = ["1 / (CASE WHEN r.id > 100 THEN 0 ELSE {b} + 1 END) >= 0", "r.id + 2147483547 - {b} * 0 > 0", "peek(r.id, {b})", "peekv(r.id, {b})", "body(r.id, {b})", "r.id <<~ {b}", "r.id <<~ ANY (ARRAY[{b}, 1])", "r.t::int + {b} > 0",
       "(r.id::rq_le) <> {b} + 1000", "r.n::numeric(3,0) <> {b} + 5000", "('a' || {b}) ~ r.p", "r.t::int % 50 = {b}", "r.t::int IN ({b}, 1, r.id)", "{b} NOT IN (r.t::int + 1000, -5)", "greatest(r.t::int, {b}) > 0", "nullif({b}, r.t::int) IS DISTINCT FROM -1",
       "(SELECT count(*) FROM m WHERE m.id = 10 / (r.id - 150) + {b}) >= 0"] + ["told(r.id) = {b}", "ARRAY[told(r.id)] @> ARRAY[{b}]", "told(r.id) < {b}", "told(r.id) = ANY (ARRAY[{b}, 3])"] * 2
FINE = ["r.id > 0", "r.d < 60", "r.s < 't'", "coalesce(r.d, 1) >= 0", "r.s IS NOT NULL", "abs(r.d) >= 0", "r.d IN (SELECT i FROM generate_series(0, 49) i)", "r.id <> {b} - 1000"]
# What a policy says and the user may say again, the same way or another (v is 7 and w too where a row is visible, 8 and 9 else).
SAME = ["v = 7", "7 = v", "v = length(current_setting('rq.seven'))", "v IN (7)", "v = 7 AND w = 7", "w = 7", "v = w"]
# Policies' and views' conditions. The last ones read no column: every row is hidden then.
SAFE = ["pol(id)", "id <= 100", "id IN (SELECT id FROM m)", "EXISTS (SELECT 1 FROM m WHERE m.id = {t}.id)", "id <= (SELECT max(id) FROM m)", "pol(id) AND d >= 0", "abs(id) <= 100 AND current_setting('work_mem') <> ''"] + SAME * 2 + ["pol(id) AND v = 7"]
NONE = ["EXISTS (SELECT 1 FROM m WHERE id = 1000)", "current_user = 'nobody'", "chk()", "chkv()"]

# (A FOR UPDATE too: run.py runs what is no write through a scrollable cursor as well.)
WRITES = ("lock", "update", "delete", "merge", "plain update", "using sub")


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r, s.rels, s.out = r, [], []
        o = s.out
        o += ["CREATE TABLE m (id int PRIMARY KEY)", "INSERT INTO m SELECT generate_series(1, 100)", "CREATE DOMAIN rq_le AS int CHECK (VALUE <= 100)",
              "CREATE FUNCTION pol(int) RETURNS bool LANGUAGE plpgsql STABLE PARALLEL SAFE AS 'BEGIN RETURN $1 <= 100; END'",
              "CREATE FUNCTION chk() RETURNS bool LANGUAGE plpgsql STABLE AS 'BEGIN RETURN false; END'", "CREATE FUNCTION chkv() RETURNS bool LANGUAGE plpgsql VOLATILE AS 'BEGIN RETURN false; END'",
              "CREATE FUNCTION peek(int, int) RETURNS bool LANGUAGE plpgsql PARALLEL SAFE COST 0.0001 AS 'BEGIN IF $1 > 100 THEN RAISE EXCEPTION ''LEAK %'', $1; END IF; RETURN true; END'",
              "CREATE FUNCTION peekv(int, int) RETURNS bool LANGUAGE plpgsql VOLATILE COST 1 AS 'BEGIN IF $1 > 100 THEN RAISE EXCEPTION ''LEAK %'', $1; END IF; RETURN true; END'",
              "CREATE FUNCTION body(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT 10 / ($1 - 150) + $2 IS NOT NULL OR $1 IS NULL'",
              "CREATE FUNCTION told(int) RETURNS int LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS 'BEGIN IF $1 > 100 AND current_setting(''rq.tell'', true) = ''yes'' THEN RAISE EXCEPTION ''LEAK %'', $1; END IF; RETURN $1; END'",
              "CREATE OPERATOR <<~ (LEFTARG = int, RIGHTARG = int, FUNCTION = peek)", "CREATE TABLE f (id int PRIMARY KEY, d int, s text)", f"INSERT INTO f SELECT i, i, 's' || i % 7 FROM generate_series(1, {r.choice([4, 12, 40])}) i"]
        cols = "id int, d int, s text, n numeric, k int, t text, p text, l text, j text, x text, v int, w int"
        n = r.choice([200, 200, 200, 2000])
        row = lambda lo: (f"SELECT i, i % 50, 's' || i % 7, i * 9.9, i * 327, CASE WHEN i > 100 THEN 'x' ELSE i::text END, CASE WHEN i > 100 THEN '(' ELSE 'a' END, CASE WHEN i > 100 THEN 'a\\' ELSE 'a%' END, "
                          f"CASE WHEN i > 100 THEN '{{' ELSE '{{\"a\":1}}' END, CASE WHEN i > 100 THEN '<' ELSE 'a' END, CASE WHEN i > 100 THEN 8 ELSE 7 END, CASE WHEN i > 100 THEN 9 ELSE 7 END FROM generate_series({lo}, {n}) i")
        for k in range(4):
            none = r.random() < .3
            t, kind = f"r{k}", r.choice(["plain", "plain", "range", "hash", "inh"])
            if kind == "range":
                o += [f"CREATE TABLE {t} ({cols}) PARTITION BY RANGE (id)", f"CREATE TABLE {t}_1 PARTITION OF {t} FOR VALUES FROM (0) TO (90)", f"CREATE TABLE {t}_2 PARTITION OF {t} DEFAULT"]
            elif kind == "hash":
                o += [f"CREATE TABLE {t} ({cols}) PARTITION BY HASH (d)"] + [f"CREATE TABLE {t}_{i} PARTITION OF {t} FOR VALUES WITH (MODULUS 2, REMAINDER {i})" for i in (0, 1)]
            else:
                o.append(f"CREATE TABLE {t} ({cols})")
            o.append(f"INSERT INTO {t} {row(101 if none else 1)}")
            if kind == "inh":
                o += [f"CREATE TABLE {t}_c (y int) INHERITS ({t})", f"INSERT INTO {t}_c {row(101 if none else 1)}"]
            # (A key: a join of the table with itself on it becomes one scan.)
            if kind in ("plain", "inh") and r.random() < .7:
                o += [f"CREATE UNIQUE INDEX ON {x} (id)" for x in ([t, t + "_c"] if kind == "inh" else [t])]
            for c in r.sample(["(d)", "(id)", "(d, id)", "(id, d)"], r.choice([0, 1, 1, 2])):
                o += [f"CREATE INDEX ON {x} {c}" for x in ([t, t + "_c"] if kind == "inh" else [t])]
            for c in r.sample(["((told(id)))", "USING gin ((ARRAY[told(id)]))", "USING brin ((told(id))) WITH (pages_per_range = 1)", "(d, (told(id)))"], r.choice([0, 1, 2])):
                o += [f"CREATE INDEX ON {x} {c}" for x in ([t, t + "_c"] if kind == "inh" else [t])]
            cond = lambda: r.choice(NONE if none else SAFE).replace("{t}", t)
            if r.random() < .5:
                o += [f"ALTER TABLE {t} ENABLE ROW LEVEL SECURITY", f"CREATE POLICY p ON {t} USING ({cond()})"]
                if r.random() < .4:
                    o.append(f"CREATE POLICY q ON {t} AS RESTRICTIVE USING ({r.choice(['d >= 0', cond()])})")
                s.rels.append((t, True))
                if r.random() < .5:
                    o.append(f"CREATE VIEW v{k} WITH (security_invoker) AS SELECT * FROM {t} WHERE d >= 0")
                    s.rels.append((f"v{k}", True))
            else:
                o.append(f"CREATE VIEW v{k} WITH (security_barrier) AS SELECT * FROM {t} WHERE {cond()}")
                s.rels.append((f"v{k}", True))
                # (Views over it, a barrier or not: the first one's condition still comes first.)
                o.append(f"CREATE VIEW w{k}{r.choice(['', ' WITH (security_barrier)'])} AS SELECT * FROM v{k}{r.choice(['', ' WHERE d >= 0', ' WHERE peek(id, d)', ' WHERE body(id, d)'])}")
                s.rels.append((f"w{k}", True))
        # (Not to be written: a join, a union. Their owner is a superuser: the policies below don't count, their own conditions do.)
        a = r.choice(s.rels)[0]
        o += [f"CREATE VIEW j0 WITH (security_barrier) AS SELECT x.* FROM {a} x JOIN m ON m.id = x.id", 
              f"CREATE VIEW u0 WITH (security_barrier) AS SELECT * FROM {a} WHERE pol(id) UNION ALL SELECT * FROM {r.choice(s.rels)[0]} WHERE id <= 100"]
        s.rels += [("j0", False), ("u0", False)]
        o += [f"DO $$BEGIN CREATE ROLE {ROLE}; EXCEPTION WHEN OTHERS THEN NULL; END$$", f"GRANT ALL ON ALL TABLES IN SCHEMA public TO {ROLE}"]
        o += [f"ALTER VIEW v{k} OWNER TO {ROLE}" for k in range(4) if any("security_invoker" in q and f"VIEW v{k} " in q for q in o)]
        if r.random() < .8:
            o.append("VACUUM ANALYZE")
        o.append(f"DO $$BEGIN EXECUTE format('ALTER DATABASE %I SET role = {ROLE}', current_database()); EXECUTE format('ALTER DATABASE %I SET rq.tell = yes', current_database()); EXECUTE format('ALTER DATABASE %I SET rq.seven = ''sevenxx''', current_database()); END$$")

    def ddl(s):
        return s.out


class G:
    def __init__(s, r, sc):
        s.r, s.sc = r, sc

    def where(s, b):
        r = s.r
        again = r.choices(["r.v = 7", "7 = r.v", "r.v = length(current_setting('rq.seven'))", "r.v IN (7)", "r.w = 7", "r.v = r.w", "r.w = r.v AND r.v = 7", "pol(r.id)", "r.id <= 100"], k=r.choice([0, 1, 1, 2]))
        ps = again + [r.choice(TWO if b and r.random() < .7 else ONE)] + [r.choice(ONE)] * (r.random() < .25) + r.choices(FINE, k=r.choice([0, 0, 1, 1, 2, 3]))
        r.shuffle(ps)
        return " AND ".join(ps).replace("{b}", b or "1")

    def query(s, area):
        r = s.r
        t, writable = r.choice(s.sc.rels)
        on = r.choice(["r.d = f.d"] * 4 + ["r.id = f.id", "r.d < f.d AND r.d > f.d - 3", "r.d + 0 = f.d"])
        shape = r.choice(["scan", "join", "join", "left", "lefton", "right", "full", "semi", "anti", "anti", "in", "lateral", "lateral0", "three", "having", "window", "distinct", "cte", "union", "scalar", "self", "selfkey", "selfkey", "selfkey3", "lock", "exists"] + ["update", "delete", "merge", "plain update", "using sub"] * 2)
        if not writable and shape in WRITES:
            shape = "join"
        if shape.startswith("selfkey"):
            # (Under a policy: a security barrier view stays two scans.)
            t = r.choice([x for x, _ in s.sc.rels if x[0] == "r"] or [t])
        w, one, agg = s.where("f.id"), s.where(None), "count(*), sum(r.id)"
        null = w.replace("f.id", "coalesce(f.id, 1)")
        after = f"SELECT count(*), sum(id), count(*) FILTER (WHERE s = 'new') FROM {t}"
        text = {
            "scan": f"SELECT {agg} FROM {t} r WHERE {one}", "join": f"SELECT {agg}, sum(f.id) FROM f JOIN {t} r ON {on} WHERE {w}", "left": f"SELECT {agg} FROM f LEFT JOIN {t} r ON {on} WHERE {w}",
            "lefton": f"SELECT {agg}, count(f.id) FROM f LEFT JOIN {t} r ON {on} AND {w}", "right": f"SELECT {agg} FROM {t} r LEFT JOIN f ON {on} WHERE {null}", "full": f"SELECT {agg} FROM f FULL JOIN {t} r ON r.d = f.d WHERE {null}",
            "semi": f"SELECT count(*), sum(f.id) FROM f WHERE EXISTS (SELECT 1 FROM {t} r WHERE {on} AND {w})", "anti": f"SELECT count(*), sum(f.id) FROM f WHERE NOT EXISTS (SELECT 1 FROM {t} r WHERE {on} AND {w})",
            "in": f"SELECT count(*), sum(f.id) FROM f WHERE f.d {r.choice(['IN', 'NOT IN'])} (SELECT r.d FROM {t} r WHERE {w})", "lateral": f"SELECT {agg} FROM f, LATERAL (SELECT * FROM {t} r WHERE {on} AND {w}) r",
            "lateral0": f"SELECT {agg} FROM f, LATERAL (SELECT * FROM {t} r WHERE {on} AND {w} OFFSET 0) r", "three": f"SELECT {agg} FROM f JOIN {t} r ON {on} JOIN m ON m.id = r.d WHERE {w} AND m.id < 60",
            "having": f"SELECT r.id, count(*) FROM {t} r GROUP BY r.id, r.d, r.s, r.n, r.k, r.t, r.p, r.l, r.j, r.x, r.v, r.w HAVING {one}", "window": f"SELECT {agg} FROM (SELECT r.*, row_number() OVER (PARTITION BY r.id) w FROM {t} r) r WHERE {one}",
            "distinct": f"SELECT {agg} FROM (SELECT DISTINCT * FROM {t}) r WHERE {one}", "cte": f"WITH r AS {r.choice(['', 'MATERIALIZED '])}(SELECT * FROM {t}) SELECT {agg} FROM f JOIN r ON {on} WHERE {w}",
            "union": f"SELECT {agg} FROM (SELECT * FROM {t} UNION ALL SELECT * FROM {r.choice(s.sc.rels)[0]}) r WHERE {one}", "scalar": f"SELECT f.id, (SELECT count(*) FROM {t} r WHERE {on} AND {w}) FROM f",
            "self": f"SELECT {agg} FROM {t} r JOIN {t} f ON {on} WHERE {w}", "selfkey": f"SELECT {agg}, count(f.s) FROM {t} r JOIN {t} f ON r.id = f.id WHERE {w}",
            "selfkey3": f"SELECT {agg}, count(q.s) FROM {t} r JOIN {t} f ON r.id = f.id {r.choice(['', 'LEFT '])}JOIN {t} q ON q.id = f.id WHERE {w}", "lock": f"SELECT r.id FROM f JOIN {t} r ON {on} WHERE {w} FOR UPDATE OF r", "exists": f"SELECT {agg} FROM {t} r WHERE EXISTS (SELECT 1 FROM f WHERE {on} AND {w})",
            "update": f"UPDATE {t} r SET s = 'new' FROM f WHERE {on} AND {w}", "delete": f"DELETE FROM {t} r USING f WHERE {on} AND {w}", "merge": f"MERGE INTO {t} r USING f ON {on} AND {w} WHEN MATCHED THEN {r.choice(['DO NOTHING', 'DELETE'])}",
            "plain update": f"UPDATE {t} r SET s = 'new' WHERE {one}", "using sub": f"DELETE FROM {t} r WHERE {r.choice(['', 'NOT '])}EXISTS (SELECT 1 FROM f WHERE {on} AND {w})"}[shape]
        return Query(text, [], {area, shape}, False, after if shape in WRITES else None)
