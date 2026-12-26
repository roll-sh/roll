"""Where a condition is checked (area `placed`): conditions of WHERE and ON whose values come through sub-selects, CASE or a
volatile call, at any place of a tree of outer joins, LATERAL items, sub-selects and WITH items. One that ends up a join too
high drops the rows an outer join adds; one that stays where the scan below no longer gives its column reads NULL.

The tables are tiny, one is empty, and most are never analyzed: which join comes first, and whether an index alone is
read, changes from query to query. Sub-selects return constants as well: such an output is gone once they are pulled up.
"""
from gen import Query


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r = r

    def ddl(s):
        r, o = s.r, []
        for t in ("t0", "t1", "t2", "t3"):
            n = r.choice([0, 1, 1, 2, 7, 7, 30])
            o.append(f"CREATE TABLE {t} (id int{r.choice(['', ' PRIMARY KEY', ' PRIMARY KEY'])}, a int, b int)")
            o.append(f"INSERT INTO {t} SELECT i, CASE WHEN i % 5 > 0 THEN i % 4 END, i * 3 % 7 FROM generate_series(1, {n}) i")
            o += [f"CREATE INDEX ON {t} ({c})" for c in r.sample(["a", "b", "b, a", "id, a"], r.choice([0, 0, 1, 2]))]
            if r.random() < .3:
                o.append(f"{r.choice(['', 'VACUUM '])}ANALYZE {t}")
        return o


class G:
    def __init__(s, r, sc):
        s.r, s.n = r, 0

    def name(s, p):
        s.n += 1
        return f"{p}{s.n}"

    def wrap(s, v):
        """`v` as it is, or through something the planner can't take apart."""
        r = s.r
        return r.choice(["{v}", "{v}", "(SELECT {v})", "(SELECT {v})", "(SELECT (SELECT {v}))", "CASE WHEN (SELECT {v}) IS NOT NULL THEN {v} END", "coalesce((SELECT {v}), 3)", "(SELECT max(q.a) FROM t1 q WHERE q.id = {v})",
                         "(ARRAY(SELECT {v}))[1]", "{v} + (random() * 0)::int", "(SELECT count(*)::int FROM t2 q WHERE q.b < {v})", "(WITH c AS (SELECT {v} k) SELECT k FROM c)"]).replace("{v}", v)

    def pred(s, near, far=()):
        """A condition over the values `near`, sometimes with one of the row outside."""
        r = s.r
        a, b = r.choice(near), r.choice(list(far) or near) if r.random() < .6 else r.choice(near + ["2", "1"])
        k = r.random()
        if k < .3:
            # (What a pull-up makes a condition on one relation of, when `b` is a constant or the row outside's.)
            return f"{a} {r.choice(['=', '<', '>=', '<>'])} (SELECT {b})" if r.random() < .7 else f"(SELECT {a}) {r.choice(['=', '<', '>='])} {b}"
        if k < .55:
            return f"{s.wrap(a)} {r.choice(['=', '<', '>=', '<>', '<=', 'IS DISTINCT FROM'])} {s.wrap(b)}"
        if k < .7:
            return f"{r.choice(['', 'NOT '])}EXISTS (SELECT 1 {r.choice(['', 'FROM t3 q '])}WHERE {a} {r.choice(['=', '<', '>='])} {b})"
        if k < .85:
            return f"{a} {r.choice(['IN', 'NOT IN', '> ANY', '<= ALL'])} (SELECT {b}{r.choice(['', '', ' + 1', ' UNION ALL SELECT 2'])})"
        return f"({s.pred(near, far)} {r.choice(['AND', 'OR'])} {s.pred(near, far)})" if k < .95 else f"{s.wrap(a)} IS {r.choice(['', 'NOT '])}NULL"

    def item(s, d, out, lateral):
        """(FROM item, its values)."""
        r = s.r
        t = f"t{r.randrange(4)}"
        if d <= 0 or r.random() < .4:
            n = s.name("n")
            return f"{t} {n}", [f"{n}.id", f"{n}.a", f"{n}.b"]
        n = s.name("s")
        see = out if lateral and r.random() < .7 else []
        if r.random() < .5:
            # (Pulled up whole: its outputs are a column, a constant or a value of the row outside.)
            m = s.name("n")
            y, z = (r.choice([f"{m}.a", f"{m}.id", "2", r.choice(see or ["1"])]) for _ in "yz")
            return f"{'LATERAL ' if see else ''}(SELECT {y} y, {z} z FROM {t} {m}{r.choice(['', '', '', ' OFFSET 0'])}) {n}" if r.random() < .75 or not see else f"LATERAL (SELECT {r.choice(see)} y, 3 z{r.choice(['', ' OFFSET 0'])}) {n}", [f"{n}.y", f"{n}.z"]
        body, vals = s.tree(d - 1, see)
        cols = [r.choice([r.choice(vals), r.choice(vals), s.wrap(r.choice(vals)), "2", r.choice(vals + see)]) for _ in "yz"]
        w = f" WHERE {s.pred(vals, see)}" if r.random() < .5 else ""
        q = f"SELECT {cols[0]} y, {cols[1]} z FROM {body}{w}"
        if not see and r.random() < .15:
            q = f"WITH {n}w AS {r.choice(['', 'MATERIALIZED '])}({q}) SELECT * FROM {n}w"
        return f"{'LATERAL ' if see else ''}({q}{r.choice(['', '', '', ' OFFSET 0'])}) {n}", [f"{n}.y", f"{n}.z"]

    def tree(s, d, out=()):
        r, out = s.r, list(out)
        text, vals = s.item(d, out, bool(out))
        for _ in range(r.choice([0, 1, 1, 2])):
            kind = r.choice(["JOIN", "JOIN", "LEFT JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN", ","])
            it, v = s.item(d, vals + out, kind in ("JOIN", "LEFT JOIN", ","))
            if kind == ",":
                text, vals = f"({text}) CROSS JOIN {it}" if " JOIN " in text else f"{text} CROSS JOIN {it}", vals + v
                continue
            # (A FULL JOIN takes mergeable conditions only.)
            on = f"{r.choice(vals)} = {r.choice(v)}" if kind == "FULL JOIN" else "true" if r.random() < .3 else s.pred(r.choice([v, vals + v, vals + v]), out)
            if r.random() < .25 and not it.startswith("LATERAL"):
                # (The new item joined with one more first: `a LEFT JOIN (b JOIN c ON ..) ON ..`.)
                it2, v2 = s.item(d, [], False)
                it, v = f"({it} {r.choice(['JOIN', 'LEFT JOIN'])} {it2} ON {s.pred(v + v2, out)})", v + v2
            text, vals = f"{text} {kind} {it} ON {on}", vals + v
        return text, vals

    def same(s):
        """One table joined with itself on its key, the second time in a LATERAL item whose condition reads the first."""
        r = s.r
        t, u = (f"t{r.randrange(4)}" for _ in "tu")
        a, b, c = (s.name("n") for _ in "abc")
        cols = lambda n: [f"{n}.id", f"{n}.a", f"{n}.b"]
        first, vals = f"{t} {a}", cols(a)
        if r.random() < .7:
            first, vals = f"{first} {r.choice(['JOIN', 'JOIN', 'LEFT JOIN'])} {u} {b} ON {b}.id = {a}.id{r.choice(['', '', f' AND {b}.b = {a}.b'])}", vals + cols(b)
        l = s.name("s")
        key = r.choice([v for v in vals if v.endswith(".id")])
        y, z = (r.choice(cols(c) + cols(c) + ["2"]) for _ in "yz")
        return f"{first} {r.choice(['JOIN', 'JOIN', 'LEFT JOIN'])} LATERAL (SELECT {y} y, {z} z FROM {t} {c} WHERE {c}.id = {key} AND {s.pred(cols(c), vals)}) {l} ON true", vals + [f"{l}.y", f"{l}.z"]

    def query(s, area):
        r = s.r
        while True:
            s.n = 0
            if r.random() < .12:
                text, vals, w = *s.same(), ""
            elif r.random() < .6:
                # (All of it in a LATERAL item: the conditions read the row outside too.)
                out = ["o.id", "o.a", "o.b"]
                inner, v = s.tree(r.choice([1, 1, 2]), out)
                w = f" WHERE {s.pred(v, out)}" if r.random() < .7 else ""
                sel = r.choice(["", f"{r.choice(v)} y", f"{r.choice(v)} y, {r.choice(v)} z"])
                on = "true" if r.random() < .7 or not sel else f"l.y {r.choice(['=', '<', '<>'])} o.a"
                text, vals = f"t{r.randrange(4)} o {r.choice(['JOIN', 'LEFT JOIN'])} LATERAL (SELECT {sel} FROM {inner}{w}) l ON {on}", out + (["l.y"] if sel else [])
                w = ""
            else:
                text, vals = s.tree(r.choice([1, 2, 2]))
                w = f" WHERE {s.pred(vals)}" if r.random() < .3 else ""
            sel = r.choice(["count(*)", ", ".join(r.sample(vals, min(len(vals), r.choice([1, 2])))), "", vals[0]])
            q = f"SELECT {sel} FROM {text}{w}"
            if text.count("JOIN") and len(q) < 1500:
                return Query(q, [], {area}, False)
