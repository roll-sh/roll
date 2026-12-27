"""Area `pulled`: sub-selects pulled up through one, two and three levels, with a join in the lowest that passes a row of its
own; values of every level read inside it, some twice, with outer joins between the levels, and now and then an aggregate or a set
operation as the lowest level or beside it. A level that is pulled up loses the row it was passed: what is read past that row
is counted one row off if a pass forgets it.

The columns of each level's table are integers of types of their own (equal across types, so the same classes and plans come of
them): a checked build compares the type of every value read from a row outside with the row's (`assert_numbered`), and tells of a
wrong one even where the answer is right by chance.
"""
from gen import Query

TABLES = {"t": "id int, e int", "u": "id int, e bigint", "g": "id int, x int, y bigint", "o": "v smallint, w bigint", "p": "a bigint, b smallint", "q": "c int, d bigint"}


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r = r

    def ddl(s):
        r, o = s.r, []
        for t, cols in TABLES.items():
            n = len(cols.split(","))
            key = t in "tu" and r.random() < .6
            o.append(f"CREATE TABLE {t} ({cols}{', PRIMARY KEY (id)' if key else ''})")
            rows = [[str(i + 1) if k == 0 and t in "tug" else r.choice("1122334") if r.random() < .88 else "NULL" for k in range(n)] for i in range(r.choice([3, 4, 6] if t in "tug" else [2, 3]))]
            o.append(f"INSERT INTO {t} VALUES " + ", ".join(f"({', '.join(x)})" for x in rows))
            if r.random() < .3:
                o.append(f"CREATE INDEX ON {t} ({r.choice([c.split()[0] for c in cols.split(', ')])})")
        return o + [f"ANALYZE {t}" for t in TABLES if r.random() < .85]


class G:
    def __init__(s, r, schema):
        s.r = r

    def join(s):
        return s.r.choice(["JOIN", "JOIN", "JOIN", "LEFT JOIN"])

    def val(s, vals):
        r = s.r
        a, b = r.choice(vals), r.choice(vals)
        return r.choice([a, a, a, f"{a} + {b} - 1", f"coalesce({a}, {b})", f"{a} + 0", f"greatest({a}, {b})"])

    def item(s, vals):
        "what the lowest level's join passes a row to: gives id, m"
        r, v = s.r, lambda: s.val(vals)
        w = r.choice(["", "", "", f" WHERE i.e <= {v()}", f" WHERE i.id = {v()}", f" WHERE i.e = {v()} AND i.id >= {v()}", f" WHERE i.id IN (SELECT u.id FROM u WHERE u.e >= {v()})"])
        k = r.random()
        if k < .1:
            return f"(SELECT i.id, max(i.e + {v()}) - 1 m FROM t i{w} GROUP BY i.id)"
        if k < .2:
            return f"(SELECT i.id, {v()} m FROM t i{w} {r.choice(['UNION ALL', 'UNION', 'EXCEPT'])} SELECT u.id, {v()} FROM u WHERE u.e <> {v()})"
        if k < .25:
            return f"(SELECT DISTINCT i.id, {v()} m FROM t i{w})"
        return f"(SELECT i.id, {v()} m FROM t i{w})"

    def lowest(s, vals):
        r, v = s.r, lambda: s.val(vals)
        T = r.choice("tu")
        k = r.random()
        if k < .07:
            return f"SELECT max(a2.e) z, min(a1.m) m, count(*) i FROM {T} a2 {s.join()} {s.item(vals)} a1 ON a2.id = a1.id"
        if k < .14:
            return f"SELECT i.e z, {v()} m, i.id i FROM t i WHERE i.e = {v()} UNION ALL SELECT u.e, {v()}, u.id FROM u WHERE u.id = {v()}"
        return r.choice([f"SELECT a2.e z, a1.m, a1.id i FROM {T} a2 {s.join()} {s.item(vals)} a1 ON a2.id = a1.id {s.join()} u ON a2.e = a1.m",
                         f"SELECT a2.e z, a1.m, a1.id i FROM {T} a2 {s.join()} LATERAL {s.item(vals)} a1 ON a2.e = a1.m {s.join()} {s.item(vals)} a3 ON a3.id = a2.id AND a3.m = a1.m",
                         f"SELECT a2.e z, a1.m, a1.id i FROM u {s.join()} ({T} a2 {s.join()} {s.item(vals)} a1 ON a2.id = a1.id AND a2.e >= {v()}) ON u.e = a1.m"])

    def on(s, l, vals):
        r, v = s.r, lambda: s.val(vals)
        return r.choice(["true", f"{l}.z = {v()}", f"{l}.z = {v()}", f"{l}.m = {v()}", f"{l}.z = {v()} AND {l}.m = {v()}", f"{l}.z = {v()} AND {l}.z = {v()}", f"{l}.z = {v()} AND {l}.i >= {v()}"])

    def level(s, tables, vals):
        "the tables outside in, each joined with what is below it"
        if not tables:
            return s.lowest(vals)
        r, t = s.r, tables[0]
        mine = [f"{t}.{c.split()[0]}" for c in TABLES[t].split(", ") if c.split()[0] != "id"]
        below = s.level(tables[1:], vals + mine * 2)
        l = "l" + t
        extra = r.choice(["", "", "", f" WHERE {mine[0]} IS NOT NULL", f" WHERE {l}.z = {s.val(vals + mine)}"])
        out = f"SELECT {l}.z, {r.choice([l + '.m', l + '.m', mine[-1]])} m, {l}.i"
        return f"{out} FROM {t} {s.join()} LATERAL ({below}) {l} ON {s.on(l, vals + mine)}{extra}"

    def query(s, area):
        r = s.r
        n = r.choice([1, 2, 2, 2, 3, 3])
        ts = r.sample(["g", "o", "p", "q"], n)
        t = ts[0]
        mine = [f"{t}.{c.split()[0]}" for c in TABLES[t].split(", ") if c.split()[0] != "id"]
        below = s.level(ts[1:], mine * 2)
        if r.random() < .25:
            text = f"SELECT {', '.join(mine)}, (SELECT string_agg(concat(z.z, '/', z.m, '/', z.i), ',' ORDER BY z.z, z.m, z.i) FROM ({below}) z WHERE {s.on('z', mine)}) FROM {t}"
        else:
            text = f"SELECT {', '.join(mine)}, z.* FROM {t} {s.join()} LATERAL ({below}) z ON {s.on('z', mine)}"
        return Query(text, [], {area, f"levels{n}"}, False)
