"""Values of the row outside, handed through (area `outer`): `(SELECT o.id i, y FROM t) s`, read above and below outer joins. Two kinds of queries,
from the review of LATERAL pull-up (cand/a368-4) that found most of what was wrong there:

- rows of LATERAL items whose own sub-selects hand on the outer row's values, constants and mixtures of both, some of them under outer
  joins, several on one level, the later ones reading the earlier;
- outer joins whose nullable side is several items, one of them such a sub-select, with an ON condition over the value it hands on and
  nothing of the preserved side, in scalar sub-selects, EXISTS and LATERAL items.

What goes wrong is where a value is evaluated (before or after a join has nulled its row), where a condition over it is checked, and
which row a loop passes in.
"""
from gen import Query

BASE = ["ta", "tb", "tc", "td"]


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r = r

    def ddl(s):
        r, o = s.r, []
        for t in BASE:
            n = r.choice([0, 1, 1, 3, 3, 8, 8, 8, 25])
            o.append(f"CREATE TABLE {t} (id int{r.choice(['', ' PRIMARY KEY', ' PRIMARY KEY'])}, x int, y int{r.choice(['', '', ' NOT NULL'])})")
            o.append(f"INSERT INTO {t} SELECT i, CASE WHEN i % 4 > 0 THEN i % {r.choice([3, 5, 7])} END, i * {r.choice([2, 3, 5])} % 7 FROM generate_series(1, {n}) i")
            o += [f"CREATE INDEX ON {t} ({c})" for c in r.sample(["x", "y", "y, x", "id, x", "x) WHERE (y > 1"], r.choice([0, 0, 1, 2]))]
        o += ["CREATE TABLE pa (id int PRIMARY KEY, x int, y int) PARTITION BY RANGE (id)", "CREATE TABLE pa1 PARTITION OF pa FOR VALUES FROM (MINVALUE) TO (4)",
              "CREATE TABLE pa2 PARTITION OF pa FOR VALUES FROM (4) TO (MAXVALUE)", f"INSERT INTO pa SELECT i, nullif(i % 5, 4), i % 3 FROM generate_series(1, {r.choice([0, 3, 9, 16])}) i"]
        if r.random() < .6:
            # (Each column of a type of its own: a value read by another's number is an error of the checked build, deepen::assert_numbered.)
            o = [q.replace(" x int, y int", " x bigint, y smallint") for q in o]
        return o + [f"{r.choice(['', 'VACUUM '])}ANALYZE {t}" for t in BASE + ["pa"] if r.random() < .35]


class G:
    def __init__(s, r, sc):
        s.r, s.n = r, 0

    def name(s, p="n"):
        s.n += 1
        return f"{p}{s.n}"

    def cols(s, n):
        return [f"{n}.id", f"{n}.x", f"{n}.y"]

    def table(s):
        n = s.name()
        return f"{s.r.choice(BASE + BASE + ['pa'])} {n}", s.cols(n)

    def value(s, own, see):
        """An output of a sub-select: mostly not a column of its own."""
        r = s.r
        o = r.choice(see) if see else "2"
        w = [o, o, f"{o} + 1", f"coalesce({o}, 7)", "5", "NULL::int"]
        if own:
            c = r.choice(own)
            w += [c, c, c, f"coalesce({c}, {o})", f"{c} + {o}"]
        return r.choice(w)

    def small(s, see, d):
        """A sub-select over nothing, a table, or a join of its own."""
        r, n = s.r, s.name("s")
        lat, k = "LATERAL " if see else "", r.random()
        out = lambda v: f"{s.value(v, see)} id, {s.value(v, see)} x, {s.value(v, see)} y"
        if k < .3:
            return f"{lat}(SELECT {out([])}) {n}", s.cols(n)
        if k < .75 or d <= 0:
            text, c = s.table()
            o = r.choice(see) if see else "2"
            w = r.choice(["", "", f" WHERE {r.choice(c)} = {o}", f" WHERE {o} > 1", f" WHERE (SELECT {r.choice(c)}) <= {o}"])
            return f"{lat}(SELECT {out(c)} FROM {text}{w}) {n}", s.cols(n)
        text, v = s.body(see, d - 1)
        return f"{lat}(SELECT {out(v)} FROM {text}) {n}", s.cols(n)

    def cond(s, a, b, see):
        r = s.r
        l = [r.choice(a) if a and r.random() < .5 else r.choice(b), r.choice(b)]
        r.shuffle(l)
        if see and r.random() < .25:
            l[0] = r.choice(see)
        x = r.choice(["{0} = {1}", "{0} = {1}", "{0} <= {1}", "{0} <> {1}", "{0} IS NULL", "{1} IS NOT NULL", "coalesce({0}, 2) = {1}", "(SELECT {0}) = {1}", "{0} IS NOT DISTINCT FROM {1}",
                      "{0} IN ({1}, 2)", "{0} IN (SELECT q.x FROM tc q)", "true", "EXISTS (SELECT 1 FROM tb q WHERE q.id = {0} AND q.x <= {1})"]).format(*l)
        return x if r.random() < .75 else f"{x} AND {s.cond(a, b, see)}"

    def body(s, see, d):
        r = s.r
        text, v = s.table() if r.random() < .65 else s.small(see, d)
        for _ in range(r.choice([1, 1, 2, 2, 3])):
            kind = r.choice(["JOIN", "JOIN", "LEFT JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"])
            it, w = s.table() if r.random() < .3 else s.small(see, d)
            if r.random() < .15:
                it2, w2 = s.table()
                it, w = f"({it} {r.choice(['JOIN', 'LEFT JOIN'])} {it2} ON {s.cond(w, w2, see)})", w + w2
            on = f"{r.choice(v)} = {r.choice(w)}" if kind == "FULL JOIN" else s.cond(v, w, see)
            text, v = f"{text} {kind} {it} ON {on}", v + w
        return text, v

    def items(s):
        r = s.r
        text, v = s.table()
        for _ in range(r.choice([1, 1, 2, 2, 3])):
            if r.random() < .8:
                l, kind = s.name("l"), r.choice(["JOIN", "LEFT JOIN", "LEFT JOIN"])
                b, w = s.body(v, r.choice([0, 1, 1]))
                out = lambda: r.choice([r.choice(w), r.choice(w), r.choice(w), r.choice(v), f"coalesce({r.choice(w)}, 8)", "6", f"{r.choice(w)} + {r.choice(v)}", f"({r.choice(w)} IS NULL)::int"])
                it = f"LATERAL (SELECT {out()} id, {out()} x, {out()} y FROM {b}{r.choice(['', '', f' WHERE {s.cond(v, w, v)}'])}) {l}"
                w = s.cols(l)
            else:
                (it, w), kind = s.table(), r.choice(["JOIN", "LEFT JOIN", "RIGHT JOIN"])
            text, v = f"{text} {kind} {it} ON {r.choice(['true', s.cond(v, w, [])])}", v + w
        w = f" WHERE {s.cond(v, v, [])}" if r.random() < .3 else ""
        return f"SELECT {r.choice(['count(*)', ', '.join(r.sample(v, 3)), ', '.join(v[-3:]), f'count(*), sum({v[-1]}), count({v[-2]})'])} FROM {text}{w}"

    def side(s):
        r = s.r
        far = ["g.id", "g.x", "g.y"]

        def sub():
            n, k = s.name("a"), r.random()
            v = lambda c: r.choice([r.choice(far)] * 6 + ["2", f"coalesce({c}, {r.choice(far)})"])
            if k < .2:
                return f"(SELECT {v('1')} id, {v('1')} x, 1 y) {n}", s.cols(n)
            text, c = s.table()
            return (f"(SELECT {v(c[1])} id, {v(c[1])} x, {c[2]} FROM {text}) {n}", s.cols(n)) if k < .75 else (text, c)

        def cond(a, b):
            x, y, o = r.choice(a), r.choice(b), r.choice(far)
            return r.choice([f"{x} = {y}", f"{x} = {o}", f"{y} = {o}", f"{x} = {r.choice([1, 2, 99])}", f"{x} <= {y}", f"{y} IS NOT NULL", "true"])

        a, va = sub()
        for _ in range(r.choice([1, 1, 2])):
            b, vb = sub()
            a, va = f"{a} {r.choice(['JOIN', 'JOIN', 'LEFT JOIN'])} {b} ON {cond(va, vb)}", va + vb
        p, vp = sub()
        h = [v for v in va if not v.endswith(".y")]
        on = r.choice([f"{r.choice(h)} = {r.choice(vp)}", f"{r.choice(h)} = {r.choice(h)}", f"{r.choice(h)} = {r.choice(far)}", f"{r.choice(h)} > 0", cond(va, vp)])
        text = f"{p} LEFT JOIN ({a}) ON {on}" if r.random() < .5 else f"{a} RIGHT JOIN {p} ON {on}"
        if r.random() < .25:
            c, vc = sub()
            text = f"{text} {r.choice(['JOIN', 'LEFT JOIN'])} {c} ON {cond(vp, vc)}"
        w = f" WHERE {r.choice(vp)} IS NOT NULL" if r.random() < .2 else ""
        g, k = f"{r.choice(BASE)} g", r.random()
        if k < .5:
            return f"SELECT g.id, (SELECT {r.choice(['count(*)', f'count({r.choice(va)})', f'sum({r.choice(vp)})', f'max({r.choice(va)})'])} FROM {text}{w}) FROM {g}"
        if k < .65:
            return f"SELECT g.id FROM {g} WHERE {r.choice(['', 'NOT '])}EXISTS (SELECT 1 FROM {text}{w})"
        return f"SELECT g.id, l.* FROM {g} {r.choice(['JOIN', 'LEFT JOIN'])} LATERAL (SELECT {r.choice(va)} a, {r.choice(vp)} b FROM {text}{w}{r.choice([' OFFSET 0', '', ''])}) l ON true"

    def query(s, area):
        s.n = 0
        return Query(s.items() if s.r.random() < .5 else s.side(), [], {area}, False)
