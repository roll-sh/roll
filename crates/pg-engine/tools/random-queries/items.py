"""Joins as one FROM item (area `items`): `FROM b z, a q JOIN LATERAL (SELECT z.x ..) r ON ..` in a sub-select of `g`. Any side of the join,
and any ON clause, reads the query around it (g); any side after a LATERAL reads an item further left (z), or the sides before it.

Such a join runs in a row that is passed to it once one of its sides reads z, and what all of it reads of g has to come through that
row then (cand/a368-19: a side that read g by itself, an ON clause of a join inside, and the join's own read other values, silently).
Sides are tables, a view, sub-selects with a filter, without a FROM, over a join, a grouping, a UNION ALL, VALUES lists and
functions put in; chains of two to four, by comma, parenthesized, and as a LATERAL sub-select; a side may be a parenthesized join of its own (the first
version hadn't those, and missed that such a side, reading g by itself, has no list of what it is passed). EXISTS and scalar sub-selects in ON.
CTEs, inside a side and at the sub-select's top (wq), MATERIALIZED and not, read once, twice or not at all.
"""
import outer
from gen import Query


class Schema(outer.Schema):
    def ddl(s):
        # (Small: five of them in one query, under conditions that reject little.)
        ddl = [q.replace("generate_series(1, 25)", "generate_series(1, 7)").replace("generate_series(1, 16)", "generate_series(1, 7)").replace("generate_series(1, 9)", "generate_series(1, 6)") for q in super().ddl()]
        # (g's tables filled nearly always: no row of g, and the sub-select isn't run.)
        ddl = [q.replace("generate_series(1, 0)", "generate_series(1, 5)") if q[:15] in ("INSERT INTO ta ", "INSERT INTO tb ", "INSERT INTO td ") and s.r.random() < .93 else q for q in ddl]
        if s.r.random() < .6:
            # (Each column of a type of its own: a value read by another's number is an error of the checked build, deepen::assert_numbered.)
            ddl = [q.replace(" x int, y int", " x bigint, y smallint") for q in ddl]
        return ddl + ["CREATE VIEW vi AS SELECT id, x, y FROM tb WHERE x IS DISTINCT FROM 4",
                                "CREATE FUNCTION fr(bigint, bigint) RETURNS TABLE (id int, x bigint, y int) LANGUAGE sql STABLE AS 'SELECT id, x + $1, y::int FROM tb WHERE y < $2'",
                                "CREATE FUNCTION plus(bigint) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT $1 + 1'"] + (
            # (Mostly with statistics: without, 18.6 expects thousands of rows of each and compiles every query, 0.1 to 0.4 s.)
            [f"ANALYZE {t}" for t in outer.BASE + ["pa"]] if s.r.random() < .85 else [])


class G:
    def __init__(s, r, sc):
        s.r, s.with_ = r, False

    def val(s, own=(), z=False):
        """A value: mostly of g, or of z, or of the items `own`."""
        r, k = s.r, s.r.random()
        if k < .42:
            return r.choice(["g.id", "g.x", "g.y", "plus(g.x)", "g.x + g.y"])
        if k < .62 and z:
            return "z." + r.choice(["id", "x", "y"])
        if k < .84 and own:
            return r.choice(own) + "." + r.choice(["id", "x", "y"])
        return str(r.randint(0, 6))

    def side(s, a, own, z, lateral):
        """An item of the join, named `a`; `own`: the sides before it, which it reads where `lateral`."""
        r, k = s.r, s.r.random()
        L, own, z = ("LATERAL ", own, z) if lateral else ("", (), False)
        v, t = lambda: s.val(own, z), r.choice(["ta", "tb", "tc", "td", "pa", "vi"])
        if s.with_ and r.random() < .35:
            return f"wq {a}"
        if r.random() < .12:
            m, w = r.choice(["", "MATERIALIZED ", "NOT MATERIALIZED "]), f"SELECT t.id, {r.choice(['t.x', v()])} x, {v()} y FROM {t} t WHERE t.id <> {v()}"
            return f"{L}(WITH w AS {m}({w}) SELECT " + r.choice(["* FROM w", "w.id, w2.x, w.y FROM w JOIN w w2 ON w2.id = w.id", f"w.id, w.x, {v()} FROM w WHERE w.y <> {v()}"]) + f") {a}(id, x, y)"
        if k < .2:
            return f"{t} {a}"
        if k < .45:
            w = r.choice(["", f" WHERE t.{r.choice(['id', 'x', 'y'])} {r.choice(['<', '<=', '<>', '=', '>='])} {v()}"])
            return f"{L}(SELECT t.id, {r.choice(['t.x', v()])} x, {r.choice(['t.y', v()])} y FROM {t} t{w}) {a}"
        if k < .57:
            return f"{L}(SELECT {v()} id, {v()} x, {v()} y) {a}"
        if k < .65:
            return f"{L}(VALUES ({v()}, {v()}, 1), (3, {v()}, {v()})) {a}(id, x, y)"
        if k < .75:
            return f"{L}(SELECT id, x, {v()} y FROM ta WHERE id < 4 UNION ALL SELECT id, {v()}, y FROM {t} WHERE id < {v()}) {a}"
        if k < .82 and lateral:
            return f"LATERAL fr({v()}, {v()}) {a}"
        if k < .9:
            return f"{L}(SELECT count(*)::int id, max(t.x) x, {r.choice(['1', v()])} y FROM {t} t WHERE t.y <> {v()}) {a}"
        return f"{L}(SELECT t.id, t.x, u.y FROM {t} t {r.choice(['JOIN', 'LEFT JOIN'])} td u ON u.id = t.id AND u.x IS DISTINCT FROM {v()}) {a}"

    def inner(s, a, own, z, lateral):
        """A side that is a parenthesized join of its own: named `a` is one of its items, the others `a`_1, `a`_2."""
        r, n = s.r, [a, f"{a}_1", f"{a}_2"][:s.r.choice([2, 2, 3])]
        r.shuffle(n)
        text = s.side(n[0], own, z, lateral and r.random() < .5)
        for i in range(1, len(n)):
            kind = r.choice(["JOIN", "JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"])
            it = s.side(n[i], tuple(own) + tuple(n[:i]) if lateral else tuple(n[:i]), z and lateral, kind in ("JOIN", "LEFT JOIN") and r.random() < .5)
            on = f"{n[i]}.id = {r.choice(n[:i])}.id" + r.choice(["", f" AND {n[i]}.x = g.x"]) if kind == "FULL JOIN" else s.cond(n[:i + 1])
            text = f"{text} {kind} {it} ON {on}"
        return f"({text})"

    def cond(s, own, z=False):
        r = s.r
        c = [f"{r.choice(own)}.{r.choice(['id', 'x', 'y'])} {r.choice(['=', '<', '<=', '<>', '<>', '>=', 'IS DISTINCT FROM'])} {s.val(own, z)}" for _ in range(r.choice([1, 1, 2]))]
        if r.random() < .25:
            c.append(f"{r.choice(['g.x', 'g.y'])} {r.choice(['<>', '<', 'IS DISTINCT FROM'])} {s.val(own, z)}")
        if r.random() < .12:
            c.append(f"{r.choice(['', 'NOT '])}EXISTS (SELECT FROM tb e WHERE e.id = {r.choice(own)}.id AND e.x <> {s.val(own, z)})")
        if r.random() < .06:
            c.append(f"{r.choice(own)}.x <> (SELECT count(*) FROM tc e WHERE e.y = {s.val(own, z)})")
        return " AND ".join(c) if r.random() < .85 else "true"

    def join(s, z):
        """The join and its sides; `z`: whether an item is further left."""
        r, names = s.r, ["q0"]
        text = (s.inner if r.random() < .15 else s.side)("q0", (), z and r.random() < .3, r.random() < .6)
        for i in range(1, r.choice([2, 2, 2, 3, 3, 3, 4])):
            kind, a = r.choice(["JOIN", "JOIN", "LEFT JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"]), f"q{i}"
            it = (s.inner if r.random() < .25 else s.side)(a, tuple(names), z, kind in ("JOIN", "LEFT JOIN") and r.random() < .75)
            on = f"{a}.id = {r.choice(names)}.id" + r.choice(["", f" AND {a}.x = {r.choice(['g.x', 'g.y'])}"]) if kind == "FULL JOIN" else s.cond(names + [a])
            text, names = f"{text} {kind} {it} ON {on}", names + [a]
        return text, names

    def query(s, area):
        r = s.r
        z, s.with_ = r.random() < .85, r.random() < .2
        text, names = s.join(z)
        k, out = r.random(), names
        if z and k < .45:
            text = f"{r.choice(['ta', 'tb', 'tc'])} z, {text}"
        elif z and k < .8:
            text = f"{r.choice(['ta', 'tb', 'tc'])} z {r.choice(['JOIN', 'LEFT JOIN'])} ({text}) ON {r.choice(['true', f'z.id <> {s.val(names)}'])}"
        elif z:
            text, out = f"{r.choice(['ta', 'tb', 'tc'])} z {r.choice(['JOIN', 'LEFT JOIN'])} LATERAL (SELECT {r.choice(names)}.* FROM {text}) l ON true", ["l"]
        w = [s.cond(out, z)] if r.random() < .4 else []
        if r.random() < .25:
            w.append(f"{r.choice(['', 'NOT '])}EXISTS (SELECT FROM tb e WHERE e.id = {r.choice(out)}.id AND e.x <> {s.val(out, z)})")
        if r.random() < .15:
            w.append(f"{r.choice(out)}.id {r.choice(['', 'NOT '])}IN (SELECT e.x FROM tc e WHERE e.y <> {s.val(out, z)} AND e.x IS NOT NULL)")
        text += " WHERE " + " AND ".join(w) if w else ""
        o, k = r.choice(out), r.random()
        n = r.choice(["ta", "tb", "td"])
        W = f"WITH wq AS {r.choice(['', 'MATERIALIZED ', 'NOT MATERIALIZED '])}(SELECT t.id, {r.choice(['t.x', s.val()])} x, {s.val()} y FROM tc t WHERE t.id <> {s.val()}) " if s.with_ else ""
        if k < .6:
            q = f"SELECT g.id, ({W}SELECT count(*) || '/' || coalesce(sum({o}.x), 0) || '/' || coalesce(sum({o}.id), 0) FROM {text}) FROM {n} g"
        elif k < .75:
            q = f"SELECT g.id FROM {n} g WHERE {r.choice(['', 'NOT '])}EXISTS ({W}SELECT FROM {text})"
        else:
            q = f"SELECT g.id, d.* FROM {n} g {r.choice(['JOIN', 'LEFT JOIN'])} LATERAL ({W}SELECT {r.choice([f'count(*) c, sum({o}.y) s', f'{o}.id a, {o}.x b'])} FROM {text}) d ON true"
        return Query(q, [], {area}, False)
