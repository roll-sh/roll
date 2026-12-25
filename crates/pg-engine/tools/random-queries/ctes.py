"""CTEs and sub-selects read inside LATERAL items, at every depth (area `ctes`): run.py's area beside gen.py's.
A CTE is read by the level it is in, by one inside a LATERAL item, or by a sub-select of that one's select list."""
from gen import Query


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r = r

    def ddl(s):
        r, n = s.r, s.r.choice([24, 24, 200])
        o = ["CREATE TABLE o (id int, x int, z int)", "INSERT INTO o SELECT i, i % 5, i * 3 % 7 FROM generate_series(1, 6) i",
             "CREATE TABLE t (id int PRIMARY KEY, a int, b int)", f"INSERT INTO t SELECT i, i % 4, i % 3 FROM generate_series(1, {n}) i", "CREATE INDEX ON t (a)",
             "CREATE TABLE u (id int PRIMARY KEY, a int)", "INSERT INTO u SELECT i, i % 4 FROM generate_series(1, 7) i"]
        if r.random() < .3:
            o.append("CREATE INDEX ON t (b, a)")
        return o + ([f"ANALYZE {t}" for t in "otu"] if r.random() < .8 else [])


class G:
    def __init__(s, r, sc):
        s.r, s.n = r, 0

    def name(s):
        s.n += 1
        return f"n{s.n}"

    def val(s, sc):
        return s.r.choice(sc) if sc and s.r.random() < .85 else str(s.r.randint(0, 4))

    def expr(s, sc, d, ctes):
        r, k = s.r, s.r.random()
        if k < .55 or d <= 0:
            return s.val(sc)
        if k < .7:
            return f"({s.val(sc)} + {s.val(sc)})"
        a = s.name()
        if ctes and k < .85:
            return f"(SELECT {r.choice(['max', 'min', 'count'])}({a}.y) FROM {r.choice(ctes)} {a}{r.choice(['', f' WHERE {a}.y <= {s.val(sc)}'])})"
        return f"(SELECT {r.choice(['max', 'sum', 'count'])}({s.inner([f'{a}.id', f'{a}.a'], sc, d, ctes)}) FROM {r.choice('tu')} {a} WHERE {a}.a {r.choice(['=', '<', '='])} {s.expr(sc, d - 1, ctes)})"

    def inner(s, own, sc, d, ctes):
        """An aggregate's argument: with a column of its own level nearly always (18.6 gives it to the level around otherwise)."""
        return f"{s.r.choice(own)}{s.r.choice(['', ' + ' + s.expr(sc + own, d - 1, ctes)])}" if s.r.random() < .95 else s.expr(sc + own, d - 1, ctes)

    def rel(s, sc, d, ctes):
        r, k, a = s.r, s.r.random(), s.name()
        if k < .35 or d <= 0:
            return f"{r.choice('tu')} {a}", [f"{a}.id", f"{a}.a"]
        if ctes and k < .55:
            return f"{r.choice(ctes)} {a}", [f"{a}.y"]
        return f"LATERAL ({s.select(sc, d - 1, ctes)}) {a}", [f"{a}.y"]

    def select(s, sc, d, ctes):
        r, w = s.r, ""
        if r.random() < .45:
            c = s.name()
            w = f"WITH {c} AS {r.choice(['MATERIALIZED ', 'MATERIALIZED ', ''])}({s.select(sc, d - 1, ctes)}) "
            ctes = ctes + [c]
        f, cols = s.rel(sc, d, ctes)
        for _ in range(r.choice([0, 1, 1, 2])):
            g, more = s.rel(sc + cols, d, ctes)
            f += f" {r.choice(['JOIN', 'LEFT JOIN'])} {g} ON {r.choice(more)} {r.choice(['=', '=', '<='])} {s.expr(sc + cols, 0, ctes)}"
            cols = cols + more
        around, sc = sc, sc + cols
        f += f" WHERE {s.expr(sc, d, ctes)} {r.choice(['=', '<', '<>', '>='])} {s.expr(sc, d - 1, ctes)}" if r.random() < .5 else ""
        k = r.random()
        if k < .25:
            return f"{w}SELECT {r.choice(['max', 'count', 'sum'])}({s.inner(cols, around, d, ctes)}) y FROM {f}"
        if k < .35:
            return f"{w}SELECT DISTINCT {s.expr(sc, d - 1, ctes)} y FROM {f}"
        if k < .42:
            return f"{w}SELECT {r.choice(sc)} y FROM {f} ORDER BY 1 LIMIT 2"
        return f"{w}SELECT {s.expr(sc, d - 1, ctes)} y FROM {f}"

    def query(s, area):
        s.n = 0
        while len(q := s.select(["o.x", "o.z", "o.id"], 2, [])) > 1500:
            s.n = 0
        r = s.r
        return Query(f"SELECT o.id, count(*), count(l.y), sum(l.y) FROM o {r.choice(['JOIN', 'LEFT JOIN'])} LATERAL ({q}) l ON {r.choice(['true', 'l.y <> o.x', 'true'])} GROUP BY o.id ORDER BY o.id", [], {area}, True)
