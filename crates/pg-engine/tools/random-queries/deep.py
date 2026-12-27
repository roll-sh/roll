"""Sub-selects in sub-selects (area `deep`): IN, NOT IN, op ANY, op ALL, EXISTS, rows and scalar ones two to four levels deep, each reading
values of any level around it, in its select list as well as in its WHERE. A value of the level after next, read as one of the
next, compares with another column of the same type and gives other rows without a word.

Every column of a level holds small numbers, so that a wrong one often matches too, and seldom the same rows.
"""
from gen import Query

OPS = ["=", "=", "=", "<", "<=", "<>", ">"]


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r = r

    def ddl(s):
        r, o = s.r, []
        for t in ("t0", "t1", "t2", "t3"):
            n = r.choice([1, 4, 8, 15, 30])
            o.append(f"CREATE TABLE {t} (id int{r.choice(['', ' PRIMARY KEY', ' NOT NULL'])}, a int, b int, c int)")
            o.append(f"INSERT INTO {t} SELECT i, i % {r.choice([2, 3, 4])}, nullif(i * {r.choice([3, 5])} % {r.choice([4, 5])}, {r.choice([0, 9, 9])}), i / {r.choice([2, 3])} % 4 FROM generate_series(1, {n}) i")
            o += [f"CREATE INDEX ON {t} ({c})" for c in r.sample(["a", "b", "c, a", "b, c"], r.choice([0, 0, 1, 2]))]
            if r.random() < .5:
                o.append(f"ANALYZE {t}")
        if r.random() < .5:
            # (Each column of a type of its own: a value read by another's number is an error of the checked build, deepen::assert_numbered.)
            o = [q.replace("a int, b int, c int", "a int, b bigint, c smallint") for q in o]
        return o


class G:
    def __init__(s, r, sc):
        s.r, s.n = r, 0

    def val(s, scopes, near=.4):
        """A value: of the innermost level, or of any around it."""
        r = s.r
        lv = scopes[-1] if r.random() < near or len(scopes) == 1 else r.choice(scopes[:-1])
        v = f"{r.choice(lv)}.{r.choice('abcaabbc' if r.random() < .9 else ['id'])}"
        return v if r.random() < .85 else r.choice([f"{v} + 1", f"coalesce({v}, 2)", str(r.randrange(4)), f"abs({v})"])

    def frm(s, scopes):
        """(FROM text, its names)."""
        r = s.r
        names = []
        for _ in range(r.choice([1, 1, 1, 2])):
            s.n += 1
            names.append(f"q{s.n}")
        text = f"t{r.randrange(4)} {names[0]}"
        for x in names[1:]:
            text += f" {r.choice(['JOIN', 'JOIN', 'LEFT JOIN'])} t{r.randrange(4)} {x} ON {names[0]}.{r.choice('abc')} = {x}.{r.choice('abc')}"
        return text, names

    def cond(s, scopes, depth):
        r = s.r
        if depth > 0 and r.random() < .75:
            return s.sub(scopes, depth)
        return f"{s.val(scopes, .9)} {r.choice(OPS)} {s.val(scopes)}"

    def sub(s, scopes, depth):
        r = s.r
        text, names = s.frm(scopes)
        inner = scopes + [names]
        w = [s.cond(inner, depth - 1) for _ in range(r.choice([0, 1, 1, 2]))]
        w = " WHERE " + " AND ".join(w) if w else ""
        k = r.random()
        left = s.val(scopes, .8)
        tail = r.choice(["", "", "", "", " OFFSET 0"])
        if k < .4:
            return f"{left} {r.choice(['IN', 'IN', 'IN', 'NOT IN'])} (SELECT {r.choice(['', '', '', 'DISTINCT '])}{s.val(inner)} FROM {text}{w}{tail})"
        if k < .6:
            return f"{left} {r.choice(OPS)} {r.choice(['ANY', 'ANY', 'ALL'])} (SELECT {s.val(inner)} FROM {text}{w}{tail})"
        if k < .7:
            return f"({left}, {s.val(scopes)}) {r.choice(['IN', 'IN', 'NOT IN'])} (SELECT {s.val(inner)}, {s.val(inner)} FROM {text}{w})"
        if k < .87:
            return f"{r.choice(['', 'NOT '])}EXISTS (SELECT {s.val(inner)} FROM {text}{w})"
        return f"{left} {r.choice(OPS)} (SELECT {r.choice(['count', 'max', 'sum'])}({s.val(inner)}) FROM {text}{w})"

    def query(s, area):
        r = s.r
        s.n = 0
        text, names = s.frm([])
        depth = r.choice([1, 2, 2, 3])
        w = " AND ".join(s.cond([names], depth) for _ in range(r.choice([1, 1, 2])))
        k = r.random()
        if k < .45:
            return Query(f"SELECT {r.choice(['count(*)', f'{names[0]}.id', f'{names[0]}.id, {s.val([names])}'])} FROM {text} WHERE {w}", [], {area}, False)
        t2, n2 = s.frm([names])
        inner = f"(SELECT count(*) FROM {t2} WHERE {s.cond([names, n2], depth)})"
        if k < .8:
            return Query(f"SELECT {names[0]}.id, {inner} FROM {text}{f' WHERE {w}' if r.random() < .3 else ''}", [], {area}, False)
        return Query(f"SELECT {names[0]}.id, l.* FROM {text}{', ' if ' JOIN ' not in text else ' CROSS JOIN '}LATERAL (SELECT {s.val([names, n2])} x FROM {t2} WHERE {s.cond([names, n2], depth)}) l", [], {area}, False)
