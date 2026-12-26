"""How often things run (area `counted`): volatile functions log each call, and the log is compared with 18.6's after every statement. In SQL and
PL/pgSQL functions' bodies (inlined or not), sub-selects run once, once a row or never, branches of CASE and COALESCE that aren't taken, CTEs nobody
reads, LIMIT 0, defaults and RETURNING. Where a call stands, 18.6 runs it for each row whatever the plan (not in a WHERE beside other conditions)."""
from gen import Query

BODY = ["hit('b', i)", "hit('b', i) + hit('c', i)", "i + hit('b', 1)", "i + i", "CASE WHEN i > 2 THEN hit('b', i) ELSE i END", "(SELECT hit('b', i))", "(SELECT max(hit('b', a)) FROM t WHERE a = i)", "(SELECT count(*)::int FROM t WHERE a = i)",
        "coalesce(i, hit('b', 0))", "calm('b', i)", "(WITH x AS (SELECT hit('b', i) h) SELECT h + h FROM x)", "(WITH x AS (SELECT hit('b', i) h) SELECT i)"]


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r = r

    def ddl(s):
        r = s.r
        o = ["CREATE TABLE hits (tag text, v int)", "CREATE FUNCTION hit(t text, i int) RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN INSERT INTO hits VALUES (t, i); RETURN i; END $$",
             # (Says it is stable or immutable, and logs all the same: how often is the plan's, so only its value counts.)
             "CREATE FUNCTION calm(t text, i int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT i'",
             "CREATE TABLE t (id int PRIMARY KEY, a int, b int)", f"INSERT INTO t SELECT i, i % 5, nullif(i % 3, 0) FROM generate_series(1, {r.choice([0, 7, 20])}) i", "CREATE INDEX ON t (a)",
             "CREATE TABLE u (id int, c int)", "INSERT INTO u VALUES (1, 2), (2, 2), (3, NULL), (4, 9)", "CREATE TABLE none (id int, c int)",
             "CREATE TABLE d (id int, h int DEFAULT hit('d', 7), g int GENERATED ALWAYS AS (id + 1) STORED)", "CREATE VIEW tv AS SELECT id, hit('v', a) AS h, a FROM t"]
        for k in range(1, 5):
            vol, strict = r.choice(["VOLATILE", "VOLATILE", "VOLATILE", "STABLE"]), r.choice(["", "", " STRICT"])
            b = r.choice(BODY if vol == "VOLATILE" else [x for x in BODY if "hit" not in x])
            kind = r.random()
            if kind < .6:
                o.append(f"CREATE FUNCTION f{k}(i int) RETURNS int LANGUAGE sql {vol}{strict} AS $$ SELECT {b} $$")
            elif kind < .75:
                o.append(f"CREATE FUNCTION f{k}(i int) RETURNS int LANGUAGE sql {vol}{strict} BEGIN ATOMIC SELECT {b}; END")
            elif kind < .85:
                o.append(f"CREATE FUNCTION f{k}(i int) RETURNS int LANGUAGE sql {vol}{strict} AS $$ SELECT hit('s', 0) WHERE i > 0; SELECT {b} $$" if vol == "VOLATILE" else f"CREATE FUNCTION f{k}(i int) RETURNS int LANGUAGE sql {vol} AS $$ SELECT {b} $$")
            else:
                o.append(f"CREATE FUNCTION f{k}(i int) RETURNS int LANGUAGE plpgsql {vol}{strict} AS $$ BEGIN RETURN {b}; END $$")
        o += ["CREATE FUNCTION fs(i int) RETURNS SETOF int LANGUAGE sql " + r.choice(["VOLATILE", "VOLATILE ROWS 5"]) + " AS $$ SELECT " + r.choice(["hit('r', a)", "a", "hit('r', i) + a"]) + " FROM t WHERE a <= i ORDER BY id $$",
              "CREATE FUNCTION ft(i int) RETURNS TABLE (x int, y int) LANGUAGE sql VOLATILE AS $$ SELECT i, hit('y', i) UNION ALL SELECT i + 1, 0 $$"]
        return o + (["ANALYZE t", "ANALYZE u"] if r.random() < .7 else [])


class G:
    def __init__(s, r, sc):
        s.r = r

    def call(s, v, d=1):
        """an expression over `v` that logs, or whose parts may never run"""
        r, k = s.r, s.r.random()
        f = lambda x: r.choice([f"hit('q', {x})", f"f1({x})", f"f2({x})", f"f3({x})", f"f4({x})"])
        if k < .4 or d <= 0:
            return f(v)
        if k < .5:
            return f"CASE WHEN {v} {r.choice(['> 2', 'IS NULL', '= 1'])} THEN {s.call(v, d - 1)} ELSE {r.choice(['0', s.call(v, d - 1)])} END"
        if k < .58:
            return f"coalesce({v}, {s.call('8', d - 1)})"
        if k < .66:
            return f"(SELECT {s.call(r.choice([v, '5']), d - 1)})"
        if k < .74:
            return f"(SELECT max(z) FROM (SELECT {s.call(r.choice([v, 'c']), d - 1)} z FROM {r.choice(['u', 'none', 'u'])}{r.choice([' LIMIT 1', '', ' OFFSET 1'])}) q)"
        if k < .8:
            return f"(SELECT {s.call(v, d - 1)} WHERE {r.choice(['false', 'true', v + ' > 1', 'NULL'])})"
        if k < .86:
            return f"{f(v)} + {s.call(v, d - 1)}"
        if k < .92:
            return f"(SELECT sum(x + y)::int FROM ft({v}))"
        return f"greatest({f(v)}, {f('3')})"

    def query(s, area):
        r = s.r
        c, o = s.call, r.choice([" ORDER BY id", " ORDER BY id LIMIT 3", " ORDER BY id LIMIT 0", ""])
        q = r.choice([
            lambda: f"SELECT id, {c('a')} FROM t{o}",
            lambda: f"SELECT id, {c('a')}, {c('b')} FROM t WHERE a {r.choice(['> 2', '= 9', 'IS NULL', '< 3'])}{o}",
            lambda: f"SELECT * FROM (SELECT id, {c('a')} x FROM t OFFSET 0) s ORDER BY id",
            lambda: f"SELECT id FROM (SELECT id, {c('a')} x FROM t) s ORDER BY id",
            lambda: f"SELECT count(*), sum(x) FROM (SELECT {c('a')} x FROM t) s",
            lambda: f"SELECT x, x + x FROM (SELECT {c('a')} x, id FROM t) s ORDER BY id",
            lambda: f"WITH w AS (SELECT id, {c('a')} x FROM t) SELECT {r.choice(['count(*) FROM w', '1', '* FROM w ORDER BY id', '(SELECT max(x) FROM w), (SELECT min(x) FROM w)'])}",
            lambda: f"SELECT u.id, l.x FROM u, LATERAL (SELECT {c('u.c')} x) l ORDER BY u.id",
            lambda: f"SELECT u.id, l.x FROM u LEFT JOIN LATERAL (SELECT {c('u.c')} x WHERE u.c > 2) l ON true ORDER BY u.id",
            lambda: f"SELECT u.id, x FROM u, {r.choice(['fs(u.c) x', 'LATERAL (SELECT x + y x FROM ft(u.c)) z'])} ORDER BY 1, 2",
            lambda: f"SELECT {c('2')}, {r.choice(['fs(2)', '(ft(1)).*', 'count(*) FROM fs(3)'])}",
            lambda: f"SELECT EXISTS (SELECT {c('a')} FROM t), {c('1')}",
            lambda: f"SELECT CASE WHEN {r.choice(['true', 'false'])} THEN 1 ELSE {c('4')} END",
            lambda: f"SELECT id, h FROM tv{o}",
            lambda: f"SELECT {r.choice(['id', 'count(*)', 'max(h)'])} FROM tv" + (" ORDER BY id" if r.random() < 0 else ""),
            lambda: f"INSERT INTO d (id) SELECT {c('c')} FROM u RETURNING id, h, g",
            lambda: f"INSERT INTO d VALUES (1), (2){r.choice([' RETURNING ' + c('id'), ' RETURNING 1', ''])}",
            lambda: f"UPDATE t SET b = {c('a')} WHERE a = {r.choice('1239')}{r.choice([' RETURNING id, b', ' RETURNING ' + c('id'), ''])}",
            lambda: f"DELETE FROM t WHERE a = 1 RETURNING {c('b')}",
            lambda: f"WITH w AS (INSERT INTO d (id) SELECT id FROM u RETURNING {c('id')} x) SELECT {r.choice(['count(*) FROM w', '1'])}",
            lambda: f"SELECT a, {c('a')}, count(*) FROM t GROUP BY a ORDER BY a",
            lambda: f"SELECT a, max({c('b')}) FROM t GROUP BY a ORDER BY a",
            lambda: f"SELECT {c('1')} UNION ALL SELECT {c('2')} FROM u",
            lambda: f"SELECT id FROM t ORDER BY id LIMIT {r.choice(['(SELECT hit(chr(108), 2))', 'f1(2)', 'hit(chr(108), 1)'])}",
        ])()
        return Query(q, [], {area}, False, "SELECT tag, v, count(*) FROM hits GROUP BY tag, v")
