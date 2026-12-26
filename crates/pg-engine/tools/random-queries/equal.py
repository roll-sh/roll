"""Equivalence classes of our own making (area `equal`): three to five columns over two to four tables made equal by conditions of
ON, WHERE, EXISTS and IN, some of them on one table, and beside those conditions with other operators between the very same
columns, either way round. A class's equality that is taken for checked because such a condition is there gives rows too many.

Values repeat in a small range, so that equal columns are common; tables are plain, partitioned, inherited or analyzed never,
with full, partial and two-column indexes.
"""
from gen import Query

OPS = ["<", ">", "<=", ">=", "<>", "=", "IS DISTINCT FROM", "IS NOT DISTINCT FROM"]
C = "abc"


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r = r

    def ddl(s):
        r, o = s.r, []
        for t in ("t0", "t1", "t2", "t3"):
            n, k, ty = r.choice([1, 6, 20, 20, 60, 300]), r.choice([3, 5, 9]), [r.choice(["int", "int", "int", "bigint", "smallint", "numeric"]) for _ in C]
            cols = ", ".join(f"{c} {x}" for c, x in zip(C, ty))
            kind = r.choice(["plain", "plain", "plain", "parted", "inherited"])
            o.append(f"CREATE TABLE {t} ({cols}){' PARTITION BY LIST (a)' if kind == 'parted' else ''}")
            if kind == "parted":
                o += [f"CREATE TABLE {t}_1 PARTITION OF {t} FOR VALUES IN (0, 1, 2)", f"CREATE TABLE {t}_2 PARTITION OF {t} DEFAULT"]
            if kind == "inherited":
                o += [f"CREATE TABLE {t}_1 () INHERITS ({t})", f"INSERT INTO {t}_1 SELECT i % {k}, i * 3 % {k}, i % 3 FROM generate_series(1, {n}) i"]
            o.append(f"INSERT INTO {t} SELECT nullif(i * 7 % {k + 1}, {k}), i % {k}, CASE WHEN i % 4 = 0 THEN i % {k} ELSE i * 5 % {k} END FROM generate_series(1, {n}) i")
            for _ in range(r.choice([0, 0, 1, 2])):
                x, y = r.sample(C, 2)
                o.append(f"CREATE INDEX ON {t} ({r.choice([x, f'{x}, {y}'])}){r.choice(['', '', f' WHERE {y} > 1', f' WHERE {x} = {y}', f' WHERE {x} > {y}'])}")
            if r.random() < .6:
                o.append(f"{r.choice(['', 'VACUUM '])}ANALYZE {t}")
        return o


class G:
    def __init__(s, r, sc):
        s.r = r

    def beside(s, cls, vis):
        """A condition between two columns of the class that aren't made equal by it (or one of them and another value)."""
        r = s.r
        m = [c for c in cls if c.split(".")[0] in vis]
        x, y = r.sample(m, 2) if len(m) > 1 else (m or [f"{vis[-1]}.a"]) * 2
        if r.random() < .25:
            y = r.choice([f"{r.choice(vis)}.{r.choice(C)}", str(r.randrange(4))])
        return f"{x} {r.choice(OPS)} {y}"

    def query(s, area):
        r = s.r
        n = r.choice([2, 2, 2, 3, 3, 4])
        rel = [f"r{i}" for i in range(n)]
        tab = [f"t{r.randrange(4)}" for _ in rel]
        # (Each table gives the class a column at least, some two or all.)
        cls = [f"{x}.{c}" for x in rel for c in r.sample(C, r.choice([1, 1, 2, 2, 3]))]
        if len(cls) < 3:
            cls = cls[:1] + [f"{rel[-1]}.{c}" for c in r.sample(C, 2)]
        r.shuffle(cls)
        eqs = []
        for i in range(1, len(cls)):
            x, y = cls[i], r.choice(cls[:i])
            eqs.append((x, y) if r.random() < .5 else (y, x))
        if r.random() < .1:
            eqs.append((r.choice(cls), str(r.randrange(4))))
        semi = n > 2 and r.random() < .35
        out = rel[:-1] if semi else rel
        where, ons = [], {i: [] for i in range(1, len(out))}
        inner = []
        for x, y in eqs:
            at = [rel.index(v.split(".")[0]) for v in (x, y) if "." in v]
            e = f"{x} = {y}"
            if semi and max(at) == n - 1:
                inner.append(e)
            elif max(at) and r.random() < .6:
                ons[r.randrange(max(at), len(out))].append(e)
            else:
                where.append(e)
        for i, c in ons.items():
            c += [s.beside(cls, out[:i + 1]) for _ in range(r.choice([0, 1, 1, 2]))]
            r.shuffle(c)
        where += [s.beside(cls, out) for _ in range(r.choice([0, 0, 1]))]
        text = f"{tab[0]} {rel[0]}"
        for i in range(1, len(out)):
            kind = r.choice(["JOIN", "LEFT JOIN", "LEFT JOIN", "RIGHT JOIN"])
            text += f" {kind} {tab[i]} {rel[i]} ON {' AND '.join(ons[i]) or 'true'}"
        if semi:
            inner += [s.beside(cls, rel) for _ in range(r.choice([0, 1, 1]))]
            where.append(f"{r.choice(['', '', 'NOT '])}EXISTS (SELECT 1 FROM {tab[-1]} {rel[-1]}{' WHERE ' + ' AND '.join(inner) if inner else ''})")
        r.shuffle(where)
        sel = r.choice(["count(*)", "count(*)", ", ".join(r.sample([f"{x}.{c}" for x in out for c in C], 2)), f"{r.choice(out)}.{r.choice(C)}"])
        return Query(f"SELECT {sel} FROM {text}{' WHERE ' + ' AND '.join(where) if where else ''}", [], {area}, False)
