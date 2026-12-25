"""Values of the queries around, read from every place and at any depth (area `passed`), and outer joins in
outer joins with EXISTS / IN / NOT IN in their clauses (`nested`): run.py's areas beside gen.py's.

A value read one level off, or of another column, is of the right type and wrong. So the tables here are marked:
every column is numeric(p, 0) with a p of its own, and each mention of a table in a query is of a copy of it. A
checked build compares the p a value or a column is named with to the one of what it reads
(`exec/widths.rs`, same_column), and says XX000 where they differ, wrong rows or not.
"""
import re
from gen import Query

COPIES = 4



class Tab:
    def __init__(s, name, cols, kind): s.name, s.cols, s.kind = name, cols, kind

class Plain:
    def __init__(s, r):
        s.r, s.out, s.tables = r, [], []
        for i in range(r.choice([4, 5])): s.table(f"t{i}", r.choice(["plain", "plain", "plain", "list", "range", "hash", "multi", "inh"]), i)
    def table(s, name, kind, i):
        r, o = s.r, s.out
        cols = ["id", "a", "b", "c", "v"]
        n = r.choice([0, 12, 12, 25, 25, 40, 40]) if r.random() < .8 else 120
        d = r.choice([4, 6, 8, 12])
        body = "id int4 NOT NULL, a int4, b int4, c int4, v int4"
        if kind in ("plain", "inh"):
            o.append(f"CREATE TABLE {name} ({body})")
            if kind == "inh": o += [f"CREATE TABLE {name}_c1 () INHERITS ({name})", f"CREATE TABLE {name}_c2 (x int4) INHERITS ({name})"]
        elif kind == "list":
            o.append(f"CREATE TABLE {name} ({body}) PARTITION BY LIST (a)")
            o += [f"CREATE TABLE {name}_1 PARTITION OF {name} FOR VALUES IN (0, 1)", f"CREATE TABLE {name}_2 PARTITION OF {name} FOR VALUES IN (2, NULL)", f"CREATE TABLE {name}_3 PARTITION OF {name} FOR VALUES IN (3, 4, 5)", f"CREATE TABLE {name}_d PARTITION OF {name} DEFAULT"]
        elif kind == "range":
            o.append(f"CREATE TABLE {name} ({body}) PARTITION BY RANGE (a, b)" if r.random() < .3 else f"CREATE TABLE {name} ({body}) PARTITION BY RANGE (a)")
            two = "(a, b)" in o[-1]
            f = (lambda x: f"({x}, 0)") if two else (lambda x: f"({x})")
            mn = "(MINVALUE, MINVALUE)" if two else "(MINVALUE)"
            o += [f"CREATE TABLE {name}_1 PARTITION OF {name} FOR VALUES FROM {mn} TO {f(2)}", f"CREATE TABLE {name}_2 PARTITION OF {name} FOR VALUES FROM {f(2)} TO {f(5)}", f"CREATE TABLE {name}_d PARTITION OF {name} DEFAULT"]
        elif kind == "hash":
            o.append(f"CREATE TABLE {name} ({body}) PARTITION BY HASH (a)")
            o += [f"CREATE TABLE {name}_{k} PARTITION OF {name} FOR VALUES WITH (MODULUS 3, REMAINDER {k})" for k in range(3)]
        else:
            o.append(f"CREATE TABLE {name} ({body}) PARTITION BY LIST (a)")
            o += [f"CREATE TABLE {name}_1 PARTITION OF {name} FOR VALUES IN (0, 1, 2) PARTITION BY RANGE (b)", f"CREATE TABLE {name}_11 PARTITION OF {name}_1 FOR VALUES FROM (MINVALUE) TO (2)", f"CREATE TABLE {name}_12 PARTITION OF {name}_1 DEFAULT",
                  f"CREATE TABLE {name}_2 PARTITION OF {name} DEFAULT PARTITION BY HASH (b)", f"CREATE TABLE {name}_21 PARTITION OF {name}_2 FOR VALUES WITH (MODULUS 2, REMAINDER 0)", f"CREATE TABLE {name}_22 PARTITION OF {name}_2 FOR VALUES WITH (MODULUS 2, REMAINDER 1)"]
        nul = r.choice([0, 0, .1, .3])
        def rows(first, n):
            return ", ".join("(%d, %s, %s, %s, %d)" % (first + k, *("NULL" if r.random() < nul else r.randrange(d) for _ in range(3)), (i + 1) * 1000 + first + k) for k in range(n))
        if n: o.append(f"INSERT INTO {name} VALUES {rows(1, n)}")
        if kind == "inh":
            for c in (f"{name}_c1", f"{name}_c2"): o.append(f"INSERT INTO {c} (id, a, b, c, v) VALUES {rows(400 if c[-1] == '1' else 500, 8)}")
        idx = r.sample(["(id)", "(a)", "(b)", "(a, b)", "(b, c)", "(c DESC)", "(c) INCLUDE (v)", "((a + 1))", "(b) WHERE a IS NOT NULL", "(a, b, c)"], r.choice([0, 1, 2, 3, 4]))
        for k, x in enumerate(idx): o.append(f"CREATE INDEX {name}_i{k} ON {name} {x}")
        if r.random() < .5:
            o.append(f"CREATE UNIQUE INDEX {name}_u ON {name} (id" + (", a, b)" if kind in ("list", "range", "hash", "multi") else ")"))
        if r.random() < .8: o.append(f"{r.choice(['ANALYZE', 'VACUUM ANALYZE'])} {name}")
        s.tables.append(Tab(name, cols, kind))
    def ddl(s): return s.out

class Passed:
    """scopes: a list of lists of visible column references (strings), innermost last."""
    def __init__(s, r, sc): s.r, s.sc, s.n, s.budget = r, sc, 0, 0
    def name(s, p="r"): s.n += 1; return f"{p}{s.n}"
    def outer(s, sc):
        """A column, of a scope outside the innermost more often than not."""
        r = s.r
        for _ in range(4):
            e = s.outer_(sc)
            if not e.endswith(".v") or r.random() < .2: break
        return e
    def outer_(s, sc):
        r = s.r
        full = [x for x in sc if x]
        if not full: return str(r.randrange(8))
        if len(full) > 1 and r.random() < .7: return r.choice(r.choice(full[:-1]))
        return r.choice(full[-1])
    def own(s, sc):
        if not sc[-1]: return s.outer(sc)
        for _ in range(4):
            e = s.r.choice(sc[-1])
            if not e.endswith(".v") or s.r.random() < .2: break
        return e
    def scalar(s, sc, d=0):
        r, x = s.r, s.r.random()
        if x < .62: return s.outer(sc)
        if x < .72: return f"{s.outer(sc)} + {r.choice([0, 1, 2])}"
        if x < .78: return f"coalesce({s.outer(sc)}, {s.outer(sc)})"
        if x < .84: return str(r.randrange(8))
        if x < .97 and s.budget > 0: return s.scalar_sub(sc)
        return f"(CASE WHEN {s.pred(sc, 2)} THEN {s.outer(sc)} ELSE {s.outer(sc)} END)"
    def scalar_sub(s, sc):
        r = s.r; s.budget -= 1; k = r.random()
        inner = sc + [[]]
        frm, wh = s.from_(inner), None
        w = s.where(inner)
        e = s.scalar(inner) if r.random() < .5 else s.own(inner)
        ag = f"{s.own(inner)} * 0 + {e}" if e.split(".")[0] not in {c.split(".")[0] for c in inner[-1]} or "SELECT" in e or "CASE" in e or "coalesce" in e else e
        if k < .55: return f"(SELECT {r.choice(['max', 'min', 'count', 'sum'])}({ag})::int4 FROM {frm}{w}{s.having(inner)})"
        if k < .75: return f"(SELECT {e} FROM {frm}{w} ORDER BY {s.total(inner, e)} LIMIT 1{s.offset(sc)})"
        if k < .87: return f"(SELECT max(q.x)::int4 FROM (SELECT {e} AS x, count(*) FROM {frm}{w} GROUP BY 1{s.having(inner)}) q)"
        c = s.name("w")
        return f"(WITH {c} AS {r.choice(['', 'MATERIALIZED ', 'NOT MATERIALIZED '])}(SELECT {e} AS x FROM {frm}{w}) SELECT (min({c}.x) + count(*))::int4 FROM {c} WHERE {c}.x {r.choice(['<>', '=', '<', '>='])} {s.scalar(sc)})"
    def total(s, sc, *first): return ", ".join(list(first) + [c for c in sc[-1]])
    def offset(s, sc): return f" OFFSET {s.r.choice(['1', 'abs(coalesce(%s, 0)) %% 3' % s.outer(sc)])}" if s.r.random() < .3 else ""
    def having(s, sc):
        r = s.r
        if r.random() > .3: return ""
        outer = sc[:-1] + [[]]
        return f" HAVING count(*) {r.choice(['>', '<>', '>='])} {s.outer(outer)}" if any(sc[:-1]) else f" HAVING count(*) > {r.randrange(3)}"
    def pred(s, sc, d=0):
        r, x = s.r, s.r.random()
        a = s.own(sc)
        if x < .45: return f"{a} = {s.outer(sc)}"
        if x < .55: return f"{a} {r.choice(['<', '<=', '>', '>=', '<>'])} {s.scalar(sc)}"
        if x < .62: return f"{a} = {s.scalar(sc)}"
        if x < .67: return f"{a} {r.choice(['IN', 'NOT IN'])} ({', '.join(r.choice([s.outer(sc), str(r.randrange(8)), s.outer(sc)]) for _ in range(r.choice([1, 2, 3])))}{r.choice(['', '', '', ', NULL'])})"
        if x < .71: return f"{a} {r.choice(['= ANY', '<> ALL', '< ANY', '>= ALL', '<> ANY', '= ALL'])} (ARRAY[{s.outer(sc)}, {s.outer(sc)}])"
        if x < .74: return f"{a} IS {r.choice(['', 'NOT '])}NULL"
        if x < .77: return f"{a} IS NOT DISTINCT FROM {s.outer(sc)}"
        if x < .83: return f"({s.pred(sc, d + 1)} OR {s.pred(sc, d + 1)})" if d < 2 else f"{a} = {s.outer(sc)}"
        if x < .85: return f"NOT ({s.pred(sc, d + 1)})" if d < 2 else f"{a} = 1"
        if s.budget <= 0: return f"{a} = {s.outer(sc)}"
        s.budget -= 1
        inner = sc + [[]]
        if x < .93:
            f = s.from_(inner); w = s.where(inner)
            if r.random() < .12:
                i2 = sc + [[]]; f2 = s.from_(i2)
                return f"{r.choice(['', 'NOT '])}EXISTS (SELECT {s.own(inner)} FROM {f}{w} UNION ALL SELECT {s.own(i2)} FROM {f2}{s.where(i2)})"
            return f"{r.choice(['', '', 'NOT '])}EXISTS (SELECT 1 FROM {f}{w})"
        f = s.from_(inner); w = s.where(inner); e = s.scalar(inner) if r.random() < .3 else s.own(inner)
        op = r.choice(["IN", "IN", "NOT IN", "= ANY", "< ANY", "<> ALL", "> ALL"])
        tail = f" ORDER BY {s.total(inner, e)} LIMIT {r.choice([1, 2, 5])}" if r.random() < .2 else ""
        g = " GROUP BY 1" if not tail and r.random() < .15 else ""
        return f"{s.scalar(sc) if r.random() < .3 else a} {op} (SELECT {e} FROM {f}{w}{g}{tail})"
    def where(s, sc):
        n = s.r.choice([0, 0, 1, 1, 1, 2, 2])
        return " WHERE " + " AND ".join(s.pred(sc) for _ in range(n)) if n else ""
    def item(s, sc, lateral):
        """A FROM item: (text, its columns). sc's innermost holds the columns to its left."""
        r, x = s.r, s.r.random()
        a = s.name()
        if x < .62 or s.budget <= 0:
            t = r.choice(s.sc.tables)
            return f"{t.name} {a}", [f"{a}.{c}" for c in t.cols]
        if x < .66: return f"(VALUES ({s.outer(sc) if lateral else 1}, 1), (2, {s.outer(sc) if lateral else 3}), (3, 4)) {a}(x, y)" if not lateral else f"LATERAL (VALUES ({s.outer(sc)}, 1), (2, {s.outer(sc)})) {a}(x, y)", [f"{a}.x", f"{a}.y"]
        if x < .69: return f"generate_series(1, {'least(%s, 6)' % s.outer(sc) if lateral else 4}) {a}(x)", [f"{a}.x"]
        s.budget -= 1
        see = sc if lateral else sc[:-1] + [[]]
        q, cols = s.sub(see)
        return f"{'LATERAL ' if lateral else ''}({q}) {a}", [f"{a}.{c}" for c in cols]
    def sub(s, sc):
        """A FROM subquery; sc's innermost: what LATERAL lets it see (empty when it isn't)."""
        r, x = s.r, s.r.random()
        def simple(k=None):
            inner = sc + [[]]
            f = s.from_(inner); w = s.where(inner)
            return inner, f, w
        inner, f, w = simple()
        if x < .35: return f"SELECT {s.own(inner)} AS x, {s.scalar(inner)} AS y FROM {f}{w}", ["x", "y"]
        if x < .5: return f"SELECT {s.own(inner)} AS x, count(*)::int4 AS y, max({s.own(inner)} * 0 + {s.scalar(inner)}) AS z FROM {f}{w} GROUP BY 1{s.having(inner)}", ["x", "y", "z"]
        if x < .6: return f"SELECT DISTINCT {s.own(inner)} AS x, {s.outer(inner)} AS y FROM {f}{w}", ["x", "y"]
        if x < .7:
            e, e2 = s.own(inner), s.scalar(inner)
            return f"SELECT {e} AS x, {e2} AS y FROM {f}{w} ORDER BY {s.total(inner, '1', '2')} LIMIT {r.choice(['1', '3', '5', 'abs(coalesce(%s, 0)) %% 4 + 1' % s.outer(sc + [[]])])}", ["x", "y"]
        if x < .78:
            fr = r.choice(["", f" ROWS BETWEEN abs(coalesce({s.outer(sc + [[]])}, 0)) % 3 PRECEDING AND CURRENT ROW", f" ROWS BETWEEN 1 PRECEDING AND abs(coalesce({s.outer(sc + [[]])}, 1)) FOLLOWING"])
            return f"SELECT {s.own(inner)} AS x, sum({s.own(inner)} * 0 + {s.scalar(inner)}) OVER (PARTITION BY {s.own(inner)} ORDER BY {s.total(inner)}{fr})::int4 AS y FROM {f}{w}", ["x", "y"]
        if x < .92:
            i2, f2, w2 = simple()
            return f"SELECT {s.own(inner)} AS x, {s.scalar(inner)} AS y FROM {f}{w} UNION{r.choice([' ALL', ' ALL', ' ALL', ''])} SELECT {s.own(i2)}, {s.outer(i2)} FROM {f2}{w2}", ["x", "y"]
        c = s.name("w")
        return f"WITH {c} AS {r.choice(['', 'MATERIALIZED '])}(SELECT {s.own(inner)} AS x, {s.scalar(inner)} AS y FROM {f}{w}) SELECT p.x, q.y FROM {c} p JOIN {c} q ON p.x = q.x WHERE q.y {r.choice(['>', '<', '='])} {s.outer(sc + [['p.x', 'q.y']])}", ["x", "y"]
    def from_(s, sc):
        """A FROM list; adds its columns to sc's innermost."""
        r = s.r
        n = r.choice([1, 1, 2, 2, 3] if len(sc) > 2 else [1, 2, 2, 3, 4])
        out, _ = s.item(sc, False)
        sc[-1] += _
        for k in range(n - 1):
            kind = r.choice(["JOIN", "JOIN", "JOIN", "LEFT JOIN", "LEFT JOIN", "CROSS JOIN", "RIGHT JOIN", "FULL JOIN", ","])
            lat = kind not in ("RIGHT JOIN", "FULL JOIN") and r.random() < .6
            left = list(sc[-1])
            t, cols = s.item(sc, lat)
            if kind == ",": out, joined = f"{out} CROSS JOIN {t}", left + cols
            elif kind == "CROSS JOIN": out, joined = f"{out} CROSS JOIN {t}", left + cols
            else:
                sc[-1][:] = left + cols
                if kind == "FULL JOIN": on = f"{s.own([left])} = {s.own([cols])}"
                else:
                    on = f"{s.own([left])} = {s.own([cols])}" if r.random() < .75 else s.pred(sc[:-1] + [cols])
                    if r.random() < .5: on += f" AND {s.pred(sc[:-1] + [r.choice([left, cols, left + cols])])}"
                out, joined = f"{out} {kind} {t} ON {on}", left + cols
            sc[-1][:] = joined
        return out
    def query(s):
        r = s.r; s.n, s.budget = 0, r.choice([1, 2, 2, 3, 3, 4, 5])
        sc = [[]]
        f = s.from_(sc); w = s.where(sc)
        cols = r.sample(sc[-1], min(len(sc[-1]), 3))
        x = r.random()
        if x < .15: return f"SELECT {cols[0]}, count(*), max({s.own(sc)} * 0 + {s.scalar(sc)}) FROM {f}{w} GROUP BY {cols[0]}{s.having(sc)}", False
        t = [s.scalar(sc)] + ([s.scalar_sub(sc)] if s.budget > -2 else [])
        lst = ", ".join(cols + t)
        if x < .35:
            keys = ", ".join(str(k + 1) + r.choice(["", "", " DESC", " NULLS FIRST"]) for k in r.sample(range(len(cols) + len(t)), len(cols) + len(t)))
            return f"SELECT {lst} FROM {f}{w} ORDER BY {keys}{r.choice(['', ' LIMIT 5', ' LIMIT 3 OFFSET 2'])}", True
        return f"SELECT {lst} FROM {f}{w}", False


class Nested:
    def __init__(s, r, sc): s.r, s.sc, s.n = r, sc, 0
    def col(s, rel, v=False): return f"{rel}.{s.r.choice(['id', 'a', 'a', 'b', 'b', 'c'] + (['v'] if v else []))}"
    def rel(s):
        s.n += 1; return s.r.choice(s.sc.tables).name, f"r{s.n}"
    def clause(s, L, R, sub=True):
        r = s.r; x = r.random(); a, b = r.choice(L), r.choice(R)
        if x < .5: return f"{s.col(a)} = {s.col(b)}"
        if x < .58: return f"coalesce({s.col(a)}, {r.randrange(4)}) = {s.col(b)}"
        if x < .64: return f"{s.col(a)} + 0 = {s.col(b)}"
        if x < .70: return f"{s.col(r.choice(L + R))} IS {r.choice(['', 'NOT '])}NULL"
        if x < .76: return f"({s.col(a)} = {s.col(b)} OR {s.col(b)} IS NULL)"
        if x < .82: return f"{s.col(r.choice(L + R))} {r.choice(['<', '>=', '<>'])} {r.randrange(6)}"
        if not sub: return f"{s.col(a)} <= {s.col(b)}"
        t, q = s.rel(); o = r.choice(L + R); o2 = r.choice(L + R)
        w = r.choice(["", f" WHERE {s.col(q)} = {s.col(o)}", f" WHERE {s.col(q)} = {s.col(o)} AND {s.col(q)} <> {s.col(o2)}", f" WHERE {s.col(q)} = coalesce({s.col(o)}, 1)"])
        if r.random() < .25:
            t2, q2 = s.rel(); t = f"{t} {q} {r.choice(['JOIN', 'LEFT JOIN'])} {t2} {q2} ON {s.col(q)} = {s.col(q2)}"
        else: t = f"{t} {q}"
        y = r.random()
        if y < .5: return f"{r.choice(['', 'NOT '])}EXISTS (SELECT 1 FROM {t}{w})"
        return f"{s.col(o2)} {r.choice(['IN', 'IN', 'NOT IN'])} (SELECT {s.col(q)} FROM {t}{w})"
    def tree(s, d):
        r = s.r
        if d <= 0 or r.random() < .15:
            t, a = s.rel(); return f"{t} {a}", [a], [a]
        if r.random() < .22:
            f, vis, _ = s.tree(d - 1); s.n += 1; a = f"r{s.n}"
            c = [s.col(r.choice(vis)), s.col(r.choice(vis)), r.choice([f"coalesce({s.col(r.choice(vis))}, 5)", s.col(r.choice(vis))]), s.col(r.choice(vis))]
            w = f" WHERE {s.clause(vis, vis)}" if r.random() < .6 else ""
            return f"(SELECT {c[0]} AS id, {c[1]} AS a, {c[2]} AS b, {c[3]} AS c, 0 AS v FROM {f}{w}) {a}", [a], [a]
        l, lv, _ = s.tree(d - 1); q, rv, _ = s.tree(d - 2 if r.random() < .5 else d - 1)
        k = r.choice(["LEFT JOIN", "LEFT JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN", "JOIN", "JOIN"])
        if k == "FULL JOIN": on = f"{s.col(r.choice(lv))} = {s.col(r.choice(rv))}" + (f" AND {s.clause(lv, rv, False)}" if r.random() < .2 else "")
        else: on = " AND ".join([f"{s.col(r.choice(lv))} = {s.col(r.choice(rv))}"] * (r.random() < .85) + [s.clause(lv, rv) for _ in range(r.choice([0, 0, 1, 1, 2]))]) or "true"
        return f"({l} {k} {q} ON {on})", lv + rv, lv + rv
    def query(s):
        r = s.r; s.n = 0; f, vis, _ = s.tree(r.choice([2, 2, 3, 3, 4]))
        w = [s.clause(vis, vis) for _ in range(r.choice([0, 0, 1, 1, 2]))]
        w = f" WHERE {' AND '.join(w)}" if w else ""
        if len(vis) == 1 or r.random() < .5: return f"SELECT count(*), {', '.join(f'count({s.col(v)}), sum({s.col(v)})' for v in vis[:5])} FROM {f}{w}", False
        return f"SELECT {', '.join(s.col(v) for v in vis[:5])} FROM {f}{w}", False


class Schema(Plain):
    tz = "UTC"

    def ddl(s):
        out, p = [], [100]

        def ty(_):
            p[0] += 1
            return f"numeric({p[0]},0)"
        for m in range(COPIES):
            for q in s.out:
                q = re.sub(r"\bt(\d+)(?=_|\b)", lambda x: f"t{x[1]}{'abcd'[m]}", q)
                out.append(re.sub(r"\bint4\b", ty, q) if q.startswith("CREATE TABLE") else q)
        return out


class G:
    def __init__(s, r, sc):
        s.r, s.of = r, dict(passed=Passed(r, sc), nested=Nested(r, sc))

    def query(s, area):
        while True:
            try:
                q, ordered = s.of[area].query()
                break
            except RecursionError:
                pass
        seen = {}

        def copy(x):
            m = seen[x[2]] = seen.get(x[2], -1) + 1
            return f"{x[1]}t{x[2]}{'abcd'[m % COPIES]}"
        return Query(re.sub(r"\b((?:FROM|JOIN|,)\s*\(*)t(\d+)\b", copy, q), [], {area}, ordered)
