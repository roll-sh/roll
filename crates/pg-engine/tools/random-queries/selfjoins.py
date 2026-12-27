"""Area `selfjoins`: self-joins on a key under every kind of join, in LATERAL sub-selects that hand on values of the row
around (or mix them with their own), with clauses between the two copies. And two shapes in which self-join elimination read
a value of the wrong row: a key of two columns, one joined, the other fixed in each copy by a value of its own (no self-join,
though it may read like one), and a join whose removed copy brings a sub-select's condition into a scan inside a join.
"""
from gen import Query


class Schema:
    tz = "UTC"

    def __init__(s, r): s.r = r
    def ddl(s):
        r = s.r; o = ["CREATE FUNCTION vol(int) RETURNS int LANGUAGE plpgsql VOLATILE AS 'BEGIN RETURN $1; END'"]
        for t in "tu":
            o.append(f"CREATE TABLE {t} (id int PRIMARY KEY, x int, y int, e int)"); o.append(f"INSERT INTO {t} SELECT i, i % 4, nullif(i % 5, 3), i % 3 FROM generate_series(1, {r.choice([6, 12, 30])}) i"); r.random() < .4 and o.append(f"CREATE INDEX ON {t} ({r.choice(['x', 'e, id', 'y'])})")
        o += ["CREATE TABLE k (id int, s int, x int, w int, PRIMARY KEY (id, s))", "INSERT INTO k SELECT i, j, (i * j) % 5, i + 2 FROM generate_series(1, 9) i, generate_series(1, 3) j WHERE (i + j) % 4 > 0"]
        for t in "gh": o.append(f"CREATE TABLE {t} (id int{r.choice([' PRIMARY KEY', ''])}, x int, y int)"); o.append(f"INSERT INTO {t} SELECT i, nullif(i % 4, 3), i % 3 FROM generate_series(1, {r.choice([4, 7])}) i")
        o += ["CREATE TABLE w (id int, x int)", "INSERT INTO w SELECT i, i % 5 FROM generate_series(1, 8) i", "CREATE VIEW v AS SELECT id, x, e FROM t"]
        if r.random() < .6:
            # (Each column of a type of its own: a value read by another's number is an error of the checked build, deepen::assert_numbered.)
            o = [q.replace("x int, y int, e int", "x bigint, y smallint, e bigint").replace("x int, y int", "x bigint, y smallint").replace("x int, w int", "x smallint, w bigint").replace("(id int, x int)", "(id int, x bigint)") for q in o]
            o += [f"CREATE FUNCTION vol({t}) RETURNS {t} LANGUAGE plpgsql VOLATILE AS 'BEGIN RETURN $1; END'" for t in ("bigint", "smallint")]
        return o + [f"ANALYZE {t}" for t in "tughwk" if r.random() < .85]
class G:
    def __init__(s, r, schema): s.r, s.n = r, 0
    def nm(s, p="a"): s.n += 1; return f"{p}{s.n}"
    def val(s, o, a):
        r = s.r; q = r.choice(o); c = f"{q}.{r.choice('xyi').replace('i', 'id')}"
        return r.choice([c] * 5 + [f"{c} + 1", f"coalesce({c}, 1)", f"coalesce({c}, {a}.e)", f"{c} + {a}.x", f"CASE WHEN {a}.x > 1 THEN {c} END", f"nullif({c}, 1)", "2", f"({c} IS NULL)::int", f"{c} + {r.choice(o)}.x", f"greatest({c}, {a}.y)"])
    def one(s, o, d=0):
        "a sub-select with a self-join: (text, columns)"
        r = s.r; t = r.choice("tttu"); a, b, c = s.nm(), s.nm(), s.nm(); ref = lambda q: r.choice([f"{q}.x", f"{q}.e", f"{q}.y", f"{q}.id"])
        inner = f"(SELECT i.id, i.x, {s.val(o, 'i')} k, {s.val(o, 'i')} m, i.e FROM {t} i{r.choice(['', '', ' WHERE i.x > 0', f' WHERE i.id <> {s.r.choice(o)}.id'])})"
        op = lambda: r.choice(["=", "=", "=", "<>", "<", ">=", "IS DISTINCT FROM", "IS NOT DISTINCT FROM"])
        cl = lambda: r.choice([f"{ref(b)} {op()} {a}.k", f"{a}.k {op()} {ref(b)}", f"{ref(b)} {op()} {a}.k", f"({ref(b)} = {a}.k OR {ref(a)} = 1)", f"{ref(b)} + {a}.k > 2", f"coalesce({a}.k, 0) = {ref(b)}", f"{a}.k = {a}.m", f"{a}.k IS NULL", f"{a}.m IS NOT NULL", f"{ref(b)} = {a}.m AND {a}.k > 0", f"{ref(b)} IN ({a}.k, {a}.m)", f"vol({a}.k) = {ref(b)}", f"EXISTS (SELECT 1 FROM w WHERE w.id = {b}.id AND w.x <> {a}.k)", f"{b}.x = {b}.e", f"{ref(b)} > 1"])
        extra = r.choice(["", "", f" JOIN u {c} ON {c}.id = {a}.id", f" LEFT JOIN u {c} ON {c}.id = {a}.id AND {ref(c)} {op()} {a}.k", f" JOIN w {c} ON {c}.id = {b}.id", f" LEFT JOIN {t} {c} ON {c}.id = {b}.id AND {ref(c)} = {a}.k", f" JOIN {t} {c} ON {c}.id = {a}.id AND {ref(c)} = {a}.m"])
        j = r.choice(["JOIN", "JOIN", "JOIN", "JOIN", "LEFT JOIN", "RIGHT JOIN"]); on = r.choice([f"{b}.id = {a}.id"] * 3 + [f"{b}.id = {a}.id AND {cl()}"]); wh = " AND ".join(cl() for _ in range(r.choice([1, 1, 2, 0]))) or "true"
        f = f"{inner} {a} {j} {t} {b} ON {on}{extra}" if r.random() < .6 else f"{t} {b} {j} {inner} {a} ON {on}{extra}"
        out = f"{a}.id i, {ref(b)} p, {r.choice([a + '.k', a + '.m', ref(b)])} z"
        if r.random() < .15: return f"SELECT {out} FROM {inner} {a}, LATERAL (SELECT * FROM {t} {b} WHERE {b}.id = {a}.id AND {cl()}) {b} WHERE {wh}"
        if r.random() < .12: return f"SELECT {a}.id i, {ref(a)} p, {a}.k z FROM {inner} {a} WHERE {r.choice(['', 'NOT '])}EXISTS (SELECT 1 FROM {t} {b} WHERE {on} AND {cl()}) AND {r.choice([a + '.k IS NOT NULL', 'true', ref(a) + ' = ' + a + '.k'])}"
        return f"SELECT {out} FROM {f} WHERE {wh}"
    def half(s):
        "two copies of k, the key's first column joined, the second fixed in each"
        r = s.r; v = lambda q: r.choice(["g.x", "g.y", "g.x", "g.y", "m.e", "1", f"{q}.x + g.x - 1", f"{q}.x + g.y - 1", f"{q}.w - g.y"])
        sub = r.choice(["(SELECT count(*) FROM t z WHERE z.id <> e.id) > 0", "(SELECT count(*) FROM t z WHERE z.id <> e.id AND z.x <= g.y + 5) > 0", "e.x >= 0", "EXISTS (SELECT WHERE g.x <= g.y + 9 AND vol(e.id) > 0)"])
        first = r.choice(["", "", " JOIN u m2 ON m2.id = e.s", " JOIN h ON h.id = m.id"])
        l = f"SELECT e.id i, e.s p, q.s z FROM t m JOIN LATERAL (SELECT * FROM k e WHERE e.id = m.id AND e.s = {v('e')} AND {sub}) e ON true{first} JOIN k q ON q.id = e.id AND q.s = {v('e' if r.random() < .5 else 'q')}"
        return l if r.random() < .7 else f"SELECT q.id i, q.s p, m.x z FROM k q {r.choice(['RIGHT ', '', 'LEFT '])}JOIN t m ON m.id = q.id WHERE q.s = {v('q')} AND EXISTS (SELECT 1 FROM k e WHERE e.id = q.id AND e.s = {v('e')} AND {sub})"
    def enclosed(s):
        "a self-join by EXISTS beside another semi join, a sub-select over the row around in its conditions"
        r = s.r; q = lambda *c: " AND ".join(r.sample(c, r.randint(len(c) - 1, len(c))))
        return "SELECT q.id i, q.x p, m.id z FROM t q " + r.choice(["RIGHT JOIN", "RIGHT JOIN", "JOIN", "LEFT JOIN"]) + " u m ON m.id = q.id WHERE " + q("EXISTS (SELECT 1 FROM w WHERE 99 > g.x)", "EXISTS (SELECT 1 FROM t e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM w WHERE w.id <> e.id) > 0)",
            r.choice(["EXISTS (SELECT WHERE g.x <= g.y AND vol(q.id) > 0)", "NOT EXISTS (SELECT WHERE g.x > g.y AND vol(q.id) > 0)", "(SELECT g.x * 100 + g.y WHERE vol(q.id) > 0) > 100", "q.x < g.x", "g.y = 1", "q.e IN (g.x, g.y)"]))
    def query(s, area):
        text, after = s.text()
        return Query(text, [], {area}, False, after)
    def text(s):
        r = s.r; s.n = 0; k = r.random()
        if k < .3:
            l = r.choice([s.half, s.half, s.enclosed])()
            return r.choice([f"SELECT g.id, l.* FROM g JOIN LATERAL ({l}) l ON true", f"SELECT g.id, l.* FROM g LEFT JOIN LATERAL ({l}) l ON l.i >= g.id", f"SELECT g.id, (SELECT count(*) || '/' || coalesce(sum(l.i * l.p), 0) FROM ({l}) l) FROM g"]), None
        k = r.random(); on = lambda q, l="l": r.choice(["true", "true", f"{l}.i = {q}.id", f"{l}.z = {q}.x", f"{l}.p IS NOT NULL", f"{q}.y = 1", f"{l}.i > {q}.y"])
        J = lambda: r.choice(["LEFT JOIN", "LEFT JOIN", "LEFT JOIN", "JOIN"])
        if k < .28: return f"SELECT g.id, l.* FROM g {J()} LATERAL ({s.one(['g'])}) l ON {on('g')}", None
        if k < .38: return f"SELECT g.id, h.id, l.* FROM g {r.choice(['LEFT JOIN', 'JOIN', 'FULL JOIN', 'RIGHT JOIN'])} h ON h.id = g.id {J()} LATERAL ({s.one(['g', 'h'])}) l ON {on(r.choice('gh'))}", None
        if k < .48: return f"SELECT g.id, l.*, l2.i FROM g {J()} LATERAL ({s.one(['g'])}) l ON {on('g')} {J()} LATERAL ({s.one(['g', 'l']).replace('l.y', 'l.p').replace('l.x', 'l.z').replace('l.id', 'l.i')}) l2 ON {on('g', 'l2')}", None
        if k < .58: return f"SELECT h.id, q.* FROM h {r.choice(['LEFT JOIN', 'RIGHT JOIN', 'FULL JOIN', 'JOIN'])} (SELECT g.id gi, l.* FROM g {J()} LATERAL ({s.one(['g'])}) l ON {on('g')}) q ON q.gi = h.id{r.choice(['', ' AND h.x = 1'])}", None
        if k < .66: return f"SELECT h.id, q.* FROM h LEFT JOIN LATERAL (SELECT g.id gi, l.i FROM g {J()} LATERAL ({s.one(['g', 'h'])}) l ON {on('g')} WHERE g.id >= h.id) q ON {r.choice(['true', 'q.gi = h.id', 'q.i IS NULL'])}", None
        if k < .74: return f"SELECT g.id FROM g WHERE {r.choice(['', 'NOT '])}EXISTS (SELECT 1 FROM ({s.one(['g'])}) l WHERE {on('g')})", None
        if k < .8: return f"SELECT g.id, (SELECT count(*) || '/' || coalesce(sum(l.z), -1) FROM h {J()} LATERAL ({s.one(['g', 'h'])}) l ON {on('h')}) FROM g", None
        if k < .85: return f"SELECT g.x, count(*), count(l.i), sum(l.z) FROM g {J()} LATERAL ({s.one(['g'])}) l ON {on('g')} WHERE {r.choice(['true', 'l.i IS NULL', 'g.y >= coalesce(l.p, 0)'])} GROUP BY g.x", None
        if k < .9: return f"SELECT g.id, l.i FROM g LEFT JOIN LATERAL ({s.one(['g'])}) l ON {on('g')} WHERE l.i IS NULL OR l.i IN (SELECT w.x FROM w WHERE w.id <> g.id)", None
        src = f"(SELECT g.id gi, count(l.i)::int c, coalesce(max(l.z), 0) z FROM g {J()} LATERAL ({s.one(['g'])}) l ON {on('g')} GROUP BY g.id) q"
        return r.choice([f"UPDATE h SET x = q.c FROM {src} WHERE q.gi = h.id", f"INSERT INTO h SELECT q.gi + 100, q.c, q.z FROM {src}", f"DELETE FROM h USING {src} WHERE q.gi = h.id AND q.c = 0", f"MERGE INTO h USING {src} ON q.gi = h.id WHEN MATCHED THEN UPDATE SET x = q.c WHEN NOT MATCHED THEN INSERT VALUES (q.gi, q.c, q.z)"]), "SELECT * FROM h"
