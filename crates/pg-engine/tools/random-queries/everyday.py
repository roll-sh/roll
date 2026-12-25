"""Queries as people and ORMs write them (area `everyday`): run.py's area beside gen.py's. Small plain tables of a shop, two to
four of them joined, conditions of every common kind in ON and in WHERE, short, and very many. What random-joins.py doesn't
write: a WHERE that compares columns with each other after an outer join, second and third conditions in ON over the same
columns, OR over both sides, a WHERE that repeats the ON, ranges between columns, row comparisons."""
import re

from gen import Query

# Table: its key, its columns by family. Values are few, so that everything meets something.
TABLES = {
    "users": (["id"], dict(int=["id", "org_id", "manager_id", "age"], text=["name", "status"], date=["created"], num=["score"], bool=["active"])),
    "orgs": (["id"], dict(int=["id", "owner_id", "seats"], text=["name", "status"], date=["created"], num=["rate"], bool=["active"])),
    "orders": (["id"], dict(int=["id", "user_id", "org_id", "parent_id", "qty"], text=["status", "note"], date=["created", "shipped"], num=["total"], bool=["paid"])),
    "items": (["id"], dict(int=["id", "order_id", "product_id", "qty"], text=["note"], date=["created"], num=["price"], bool=["paid"])),
    "products": (["id"], dict(int=["id", "org_id", "stock"], text=["name", "status"], date=["created"], num=["price"], bool=["active"])),
    "tags": (["user_id", "tag"], dict(int=["user_id"], text=["tag"], date=["created"], num=["price"], bool=["active"])),
}
LINKS = {("orders", "users"): ("user_id", "id"), ("users", "orgs"): ("org_id", "id"), ("orders", "orgs"): ("org_id", "id"), ("items", "orders"): ("order_id", "id"), ("items", "products"): ("product_id", "id"), ("products", "orgs"): ("org_id", "id"),
         ("tags", "users"): ("user_id", "id"), ("orgs", "users"): ("owner_id", "id"), ("users", "users"): ("manager_id", "id"), ("orders", "orders"): ("parent_id", "id")}
TYPE = {"int": "int", "text": "text", "date": "date", "num": "numeric(8,2)", "bool": "bool"}
SHORT = {"users": "u", "orgs": "g", "orders": "o", "items": "i", "products": "p", "tags": "t"}
WORDS = ["new", "paid", "open", "a", "b", "Ann", "ab"]


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r = r

    def ddl(s):
        r, o = s.r, []
        for t, (key, fam) in TABLES.items():
            n, not_null = r.choice([0, 1, 5, 20, 20, 60, 60, 300]), r.random() < .3
            cols = [(c, f) for f, cs in fam.items() for c in cs]
            o.append(f"CREATE TABLE {t} (" + ", ".join(f"{c} {TYPE[f]}{' NOT NULL' if c in key or not_null and r.random() < .5 else ''}" for c, f in cols) + f", PRIMARY KEY ({', '.join(key)}))")
            nulls = {c: 0 if c in key or f"{c} {TYPE[f]} NOT NULL" in o[-1] else r.choice([0, 3, 5]) for c, f in cols}
            most = r.choice([4, 8, 8, 25])

            def value(k, c, f):
                a, b, m = r.choice([1, 1, 3, 7]), r.randrange(4), r.choice([3, most, most])
                e = {"int": f"(i * {a} + {b}) % {m}", "text": f"(ARRAY['new','paid','open','a','b','Ann','ab'])[1 + (i * {a} + {b}) % {min(m, 7)}]", "date": f"date '2024-01-01' + (i * {a}) % {m * 2}", "num": f"((i * {a} + {b}) % {m}) * 1.5",
                     "bool": f"(i * {a} + {b}) % {r.choice([2, 3])} = 0"}[f]
                if c in key:
                    return ("i" if len(key) == 1 else "i / 3") if f == "int" else "'t' || i % 3"
                return f"CASE WHEN (i + {b}) % {nulls[c]} > 0 THEN {e} END" if nulls[c] else e
            if n:
                o.append(f"INSERT INTO {t} SELECT " + ", ".join(value(k, c, f) for k, (c, f) in enumerate(cols)) + f" FROM generate_series(1, {n}) i")
            for c, f in cols:
                if c not in key and r.random() < (.5 if c.endswith("_id") else .15):
                    o.append(f"CREATE INDEX ON {t} ({c}{r.choice(['', '', '', ', ' + r.choice(cols)[0], ' DESC'])})")
        return o + ([f"ANALYZE {t}" for t in TABLES] if r.random() < .75 else [])


class G:
    def __init__(s, r, sc):
        s.r = r

    def ch(s, p):
        return s.r.random() < p

    def lit(s, f):
        r = s.r
        v = [{"int": lambda: r.choice([0, 1, 2, 3, 3, 4, 5, 7, 10, 20]), "text": lambda: r.choice(WORDS), "date": lambda: f"2024-01-{r.randint(1, 16):02}", "num": lambda: r.choice(["0", "1.5", "3", "4.50", "6", "10.5"]), "bool": lambda: r.choice(["true", "false"])}[f]() for _ in range(2)]
        if s.par and s.ch(.7) and len(s.params) < 5:
            s.params.append((TYPE[f].split("(")[0], [str(x) for x in v]))
            return f"\x01{len(s.params) - 1}\x02"
        return str(v[0]) if f in ("int", "num", "bool") else f"date '{v[0]}'" if f == "date" else f"'{v[0]}'"

    def col(s, a, f):
        """A column of `a`: often one the query has already, for that is where the planner has to put conditions together."""
        had = [c for c in s.had if c[0] == a and c[1] == f]
        c = s.r.choice(had) if had and s.ch(.5) else (a, f, s.r.choice(TABLES[s.of[a]][1][f]))
        s.had.append(c)
        return f"{a}.{c[2]}"

    def one(s, a, d=0):
        """A condition on one relation, or on it and a constant."""
        r, x = s.r, s.r.random()
        f = r.choice(["int", "int", "int", "text", "text", "date", "num"])
        c = s.col(a, f)
        if x < .22:
            return f"{c} = {s.lit(f)}"
        if x < .34:
            return f"{c} {r.choice(['<', '>', '<=', '>=', '<>'])} {s.lit(f)}"
        if x < .46:
            return f"{c} IS {r.choice(['', 'NOT ', 'NOT '])}NULL"
        if x < .64:  # (Two columns of one relation.)
            return f"{c} {r.choice(['=', '>', '<>', '>=', '<', '<='])} {s.col(a, f)}"
        if x < .69:
            return f"{c} {r.choice(['IN', 'IN', 'NOT IN'])} ({s.lit(f)}, {s.lit(f)}{r.choice(['', ', ' + s.lit(f), ', NULL'])})"
        if x < .73:
            return f"{c} {r.choice(['', '', 'NOT '])}BETWEEN {s.lit(f)} AND {s.lit(f)}"
        if x < .76:
            return f"{s.col(a, 'text')} {r.choice(['LIKE', 'ILIKE', 'NOT LIKE'])} '{r.choice(['a%', '%n%', 'Ann', '%'])}'"
        if x < .79:
            return r.choice(["", "NOT "]) + s.col(a, "bool") + r.choice(["", "", " IS TRUE", " IS NOT TRUE", " = false"])
        if x < .84:
            return f"coalesce({c}, {s.lit(f)}) = {s.lit(f)}"
        if x < .88:
            return f"({s.col(a, 'int')}, {s.col(a, 'int')}) {r.choice(['>', '<', '=', '>='])} ({s.lit('int')}, {s.lit('int')})"
        if x < .91:
            return f"{s.col(a, 'int')} + {r.randint(1, 3)} = {s.lit('int')}"
        if x < .94:
            return f"{c} IS {r.choice(['', 'NOT '])}DISTINCT FROM {s.lit(f)}"
        return f"({s.one(a, d + 1)} OR {s.one(a, d + 1)})" if d < 2 else f"{c} IS NOT NULL"

    def two(s, a, b, d=0):
        """A condition between two relations."""
        r, x = s.r, s.r.random()
        f = r.choice(["int", "int", "int", "int", "text", "date", "num"])
        l, m = s.col(a, f), s.col(b, f)
        if x < .45:
            return f"{l} = {m}"
        if x < .58:
            return f"{l} {r.choice(['<', '>', '<=', '>=', '<>'])} {m}"
        if x < .64:
            return f"{l} BETWEEN {m} AND {s.col(b, f)}"
        if x < .69:
            return f"{l} IS {r.choice(['', 'NOT '])}DISTINCT FROM {m}"
        if x < .74:
            return f"({s.col(a, 'int')}, {s.col(a, 'text')}) = ({s.col(b, 'int')}, {s.col(b, 'text')})" if s.ch(.5) else f"({s.col(a, 'int')}, {s.col(a, 'int')}) {r.choice(['>', '=', '<'])} ({s.col(b, 'int')}, {s.col(b, 'int')})"
        if x < .79:
            return r.choice([f"{s.col(a, 'int')} = {s.col(b, 'int')} + {r.randint(0, 2)}", f"lower({s.col(a, 'text')}) = lower({s.col(b, 'text')})", f"coalesce({s.col(a, 'int')}, 0) = {s.col(b, 'int')}", f"{s.col(a, 'int')} = coalesce({s.col(b, 'int')}, {s.lit('int')})", f"{s.col(a, 'int')} = {s.col(b, 'num')}"])
        if x < .92 and d < 2:
            return f"({s.any([a, b], d + 1)} OR {s.any([a, b], d + 1)})"
        return f"NOT ({s.any([a, b], d + 1)})" if d < 2 else f"{l} = {m}"

    def any(s, al, d=0):
        a = s.r.choice(al)
        b = s.r.choice(al)
        return s.two(a, b, d) if a != b and s.ch(.55) else s.one(a, d)

    def new(s, t):
        a = SHORT[t]
        while a in s.of:
            a += str(len(s.of))
        s.of[a] = t
        return a

    def link(s, al):
        """A table that goes with one of `al` by a key, its alias and the equality."""
        r = s.r
        a = r.choice(al)
        ls = [(y, cx, cy) for (x, y), (cx, cy) in LINKS.items() if x == s.of[a]] + [(x, cy, cx) for (x, y), (cx, cy) in LINKS.items() if y == s.of[a]]
        t, ca, cb = r.choice(ls)
        b = s.new(t)
        if s.ch(.12):
            return b, s.two(a, b)
        on = [f"{a}.{ca}", f"{b}.{cb}"]
        s.had += [(a, "int", ca), (b, "int", cb)] * 2
        return b, " = ".join(on if s.ch(.5) else on[::-1])

    def shape(s):
        """One LEFT JOIN with conditions over few columns, the WHERE over the same: where most of the planner's reasoning about
        equal columns and outer joins meets."""
        r = s.r
        a = s.new(r.choice(["users", "orders", "items", "orgs", "products"]))
        b, eq = s.link([a])
        x, y = [c[2] for c in s.had[-2:]] if s.had else ("id", "id")
        c = r.choice([z for z in TABLES[s.of[b]][1]["int"] if z != y] or [y])
        l, m, n = f"{a}.{x}", f"{b}.{y}", f"{b}.{c}"
        cs = lambda: r.choice([f"{m} {r.choice(['=', '<>', '>', '<', '>=', '<='])} {n}", f"{l} {r.choice(['=', '<>', '>', '<='])} {n}", f"{r.choice([l, m, n])} {r.choice(['=', '<>', '>', '<'])} {r.randint(0, 5)}", f"{r.choice([l, m, n])} IS {r.choice(['', 'NOT '])}NULL", eq,
                               f"({m} = {n} OR {l} = {n})", f"({m} IS NULL OR {l} = {n})", f"{m} IN ({l}, {n})", f"{l} BETWEEN {m} AND {n}", f"coalesce({n}, {l}) = {l}", s.any([a, b])])
        on = [eq] + [cs() for _ in range(r.choice([0, 1, 1, 2]))]
        r.shuffle(on)
        f, al, s.eqs = f"{s.of[a]} {a} {r.choice(['LEFT JOIN', 'LEFT JOIN', 'LEFT JOIN', 'JOIN', 'RIGHT JOIN'])} {s.of[b]} {b} ON {' AND '.join(on)}", [a, b], on
        if s.ch(.3):
            d, e = s.link(al)
            f += f" {r.choice(['LEFT JOIN', 'JOIN'])} {s.of[d]} {d} ON {e}{' AND ' + cs() if s.ch(.4) else ''}"
            al.append(d)
        return f, al, " WHERE " + " AND ".join(cs() for _ in range(r.choice([1, 1, 2, 3])))

    def tree(s):
        """FROM and its aliases."""
        r = s.r
        a = s.new(r.choice(["users", "orders", "orders", "items", "orgs", "products", "tags"]))
        f, al, s.eqs = f"{s.of[a]} {a}", [a], []
        for _ in range(r.choice([0, 1, 1, 1, 1, 2, 2, 3])):
            b, eq = s.link(al)
            kind = r.choice(["JOIN", "JOIN", "LEFT JOIN", "LEFT JOIN", "LEFT JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"])
            both = [c for c in ("id", "org_id", "status", "created") if all(any(c in x for x in TABLES[s.of[y]][1].values()) for y in (al[-1], b))]
            if len(al) == 1 and both and s.ch(.08):
                f += f" {kind} {s.of[b]} {b} USING ({', '.join(r.sample(both, 1 if s.ch(.8) else min(2, len(both))))})"
            else:
                on = [eq] + [r.choice([lambda: s.one(b), lambda: s.one(b), lambda: s.any([*al, b]), lambda: s.two(r.choice(al), b)])() for _ in range(r.choice([0, 0, 0, 1, 1, 2]))]
                if kind == "FULL JOIN":
                    on = on[:1] if re.fullmatch(r"\w+\.\w+ = \w+\.\w+", on[0]) else ["false"]
                r.shuffle(on)
                if s.ch(.1):  # (A nested join: a LEFT JOIN of a JOIN.)
                    c, e2 = s.link([b])
                    f += f" {kind} ({s.of[b]} {b} {r.choice(['JOIN', 'LEFT JOIN'])} {s.of[c]} {c} ON {e2}) ON {' AND '.join(on)}"
                    al.append(c)
                else:
                    f += f" {kind} {s.of[b]} {b} ON {' AND '.join(on)}"
                s.eqs += on
            al.append(b)
        return f, al

    def sub(s, al):
        """A sub-select in WHERE."""
        r = s.r
        a = r.choice(al)
        b, eq = s.link([a])
        more = "".join(f" AND {x}" for x in [r.choice([s.one(b), s.two(a, b), s.any([a, b])]) for _ in range(r.choice([0, 1, 1, 2]))])
        x = r.random()
        if x < .5:
            return f"{r.choice(['', 'NOT '])}EXISTS (SELECT 1 FROM {s.of[b]} {b} WHERE {eq}{more})"
        f = r.choice(["int", "int", "int", "text"])
        if x < .85:
            return f"{s.col(a, f)} {r.choice(['IN', 'IN', 'NOT IN'])} (SELECT {s.col(b, f)} FROM {s.of[b]} {b}{' WHERE ' + s.one(b) if s.ch(.6) else ''})"
        return f"{s.col(a, 'int')} {r.choice(['=', '>', '<='])} (SELECT {r.choice(['max', 'min', 'count'])}({s.col(b, 'int')}) FROM {s.of[b]} {b} WHERE {eq}{more})"

    def where(s, al):
        r, w = s.r, []
        for _ in range(r.choice([0, 1, 1, 1, 2, 2, 3])):
            x = r.random()
            if x < .10 and s.eqs:
                w.append(r.choice(s.eqs))  # (The ON once more.)
            elif x < .24 and len(al) > 1:
                a, b = r.sample(al, 2)
                w.append(f"{s.col(a, 'int')} = {s.col(b, 'int')}")
            elif x < .36:
                w.append(s.sub(al))
            else:
                w.append(s.any(al))
        return (" WHERE " + " AND ".join(w)) if w else ""

    def cols(s, al, n):
        r = s.r
        return [s.col(r.choice(al), r.choice(["int", "int", "text", "date", "num", "bool"])) for _ in range(n)]

    def agg(s, al):
        r = s.r
        c = s.col(r.choice(al), "int")
        return r.choice(["count(*)", "count(*)", f"count({c})", f"count(DISTINCT {c})", f"sum({c})", f"min({s.col(r.choice(al), 'text')})", f"max({s.col(r.choice(al), 'date')})", f"sum({s.col(r.choice(al), 'num')})", f"count(*) FILTER (WHERE {s.any(al)})", f"bool_or({s.col(r.choice(al), 'bool')})", f"round(avg({c}), 3)"])

    def keys(s, al):
        return [f"{a}.{k}" for a in al for k in TABLES[s.of[a]][0]]

    def query(s, area):
        r = s.r
        s.of, s.params, s.par, s.eqs, s.had = {}, [], s.ch(.35), [], []
        if s.ch(.06):
            return s.change(area)
        if s.ch(.4):
            f, al, w = s.shape()
        else:
            f, al = s.tree()
            w = s.where(al)
        x, ordered, page = r.random(), False, ""
        if x < .34:
            c = s.cols(al, r.choice([1, 2, 2, 3, 4]))
            if s.ch(.5):
                ks = s.keys(al)
                o = s.cols(al, r.choice([0, 1, 1, 2]))
                order = ", ".join(k + r.choice(["", "", " DESC", " NULLS FIRST"]) for k in o) + (", " if o else "") + ", ".join(ks)
                # (Rows alike in every key are the same row.)
                page, ordered = f" ORDER BY {order}" + r.choice(["", "", f" LIMIT {r.choice([1, 3, 5, 10])}", f" LIMIT 5 OFFSET {r.choice([1, 3, 10])}"]), True
            elif s.ch(.12):
                page = f" ORDER BY {c[0]} FETCH FIRST {r.choice([1, 2, 4])} ROWS WITH TIES"
            q = f"SELECT {', '.join(c)} FROM {f}{w}{page}"
        elif x < .46:
            q = f"SELECT {s.agg(al)}{', ' + s.agg(al) if s.ch(.4) else ''} FROM {f}{w}"
        elif x < .64:
            g = list(dict.fromkeys(s.cols(al, r.choice([1, 1, 2]))))
            h = r.choice(["", "", f" HAVING count(*) {r.choice(['>', '=', '<'])} {r.randint(1, 3)}", f" HAVING max({s.col(r.choice(al), 'int')}) > {r.randint(0, 5)}", f" HAVING {g[0]} IS NOT NULL"])
            q = f"SELECT {', '.join(g)}, {s.agg(al)}{', ' + s.agg(al) if s.ch(.4) else ''} FROM {f}{w} GROUP BY {', '.join(g)}{h}"
            if s.ch(.4):
                q, ordered = q + " ORDER BY " + ", ".join(k + r.choice(["", " DESC"]) for k in g), True
        elif x < .72:
            c = list(dict.fromkeys(s.cols(al, r.choice([1, 2, 3]))))
            q = f"SELECT DISTINCT {', '.join(c)} FROM {f}{w}"
            if s.ch(.4):
                q, ordered = q + " ORDER BY " + ", ".join(c) + r.choice(["", " LIMIT 3"]), True
        elif x < .77:
            g = s.cols(al, 1)[0]
            q, ordered = f"SELECT DISTINCT ON ({g}) {g}, {', '.join(s.cols(al, 2))} FROM {f}{w} ORDER BY {g}, {', '.join(s.keys(al))}", True
        elif x < .85:
            a = r.choice(al)
            b, eq = s.link([a])
            q = f"SELECT {', '.join(s.cols(al, 2))}, (SELECT {r.choice(['count(*)', 'max(' + s.col(b, 'int') + ')', 'sum(' + s.col(b, 'num') + ')'])} FROM {s.of[b]} {b} WHERE {eq}{' AND ' + s.any([a, b]) if s.ch(.5) else ''}) FROM {f}{w}"
        elif x < .90:
            g = s.cols(al, 1)[0]
            q = f"SELECT {', '.join(s.cols(al, 2))}, {r.choice(['row_number()', 'rank()', 'count(*)', 'lag(' + s.col(r.choice(al), 'int') + ')', 'sum(' + s.col(r.choice(al), 'int') + ')'])} OVER (PARTITION BY {g} ORDER BY {', '.join(s.keys(al))}) FROM {f}{w}"
        elif x < .95:
            c = s.cols(al, 2)
            q = f"WITH x AS (SELECT {c[0]} AS a, {c[1]} AS b, {s.col(r.choice(al), 'int')} AS k FROM {f}{w}) SELECT x.a, x.b, u9.name FROM x {r.choice(['JOIN', 'LEFT JOIN'])} users u9 ON u9.id = x.k{r.choice(['', ' AND u9.age > x.k', ' AND u9.org_id = x.k'])}{r.choice(['', ' WHERE u9.org_id = x.k', ' WHERE x.k IS NOT NULL', ' WHERE u9.id IS NULL'])}"
        else:
            c = s.col(r.choice(al), "int")
            q = f"SELECT {c} FROM {f}{w} {r.choice(['UNION', 'UNION ALL', 'EXCEPT', 'INTERSECT'])} "
            s.of, s.had = {}, []
            f, al = s.tree()
            q += f"SELECT {s.col(r.choice(al), 'int')} FROM {f}{s.where(al)}"
        return Query(q, s.params, {area}, ordered)

    def change(s, area):
        r = s.r
        t = r.choice(["orders", "items", "users", "products"])
        a = s.new(t)
        s.par = False
        b, eq = s.link([a])
        w = "".join(f" AND {x}" for x in [s.any([a, b]) for _ in range(r.choice([0, 1, 2]))])
        num = TABLES[t][1]["num"][0]
        q = r.choice([f"UPDATE {t} {a} SET {num} = {num} + 1 FROM {s.of[b]} {b} WHERE {eq}{w}", f"DELETE FROM {t} {a} USING {s.of[b]} {b} WHERE {eq}{w}", f"UPDATE {t} {a} SET {num} = 0 WHERE {s.one(a)} AND {r.choice(['', 'NOT '])}EXISTS (SELECT 1 FROM {s.of[b]} {b} WHERE {eq}{w})",
                      f"DELETE FROM {t} {a} WHERE {s.col(a, 'int')} {r.choice(['IN', 'NOT IN'])} (SELECT {s.col(b, 'int')} FROM {s.of[b]} {b} WHERE {s.one(b)})"])
        return Query(q, [], {area}, False, f"SELECT * FROM {t}")
