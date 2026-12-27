"""Collations (area `collated`): columns of text, varchar, char(n), name, text[] and a domain, each under a collation of its own (one that
ignores case, one that ignores accents, upper case first, German, C, the database's, which is ICU's in half of the seeds), and every form of
SQL that compares, orders, groups or hashes over them, with COLLATE here and there and casts between the types.

The values differ by case, accent and punctuation only, so that another collation nearly always gives other rows. An error counts as an answer:
18.6 refuses what has no one collation (42P22) and explicit ones that disagree (42P21).
"""
from gen import Query

WORDS = ["a", "A", "b", "B", "ab", "Ab", "aB", "_a", "a-b", "é", "É", "e", "E", "z", "Z", "ä", "", "a "]
COLLS = ["ci", "ci", "ai", "up", '"de-x-icu"', '"C"', "", "", '"en-x-icu"']
EXPL = ["ci", "ai", "up", '"de-x-icu"', '"C"', '"default"', '"en-x-icu"']
T = ("t0", "t1", "t2")
TEXTS = "abcd"
CMP = ["=", "=", "=", "<>", "<", "<=", ">", ">="]


class Schema:
    tz = "UTC"

    def __init__(s, r):
        s.r = r
        s.locale = r.choice(["", " TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C'"])

    def ddl(s):
        r = s.r
        o = ["CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", "CREATE COLLATION ai (provider = icu, locale = 'und-u-ks-level1', deterministic = false)",
             "CREATE COLLATION up (provider = icu, locale = 'und-u-kf-upper')", f"CREATE DOMAIN dt AS text COLLATE {r.choice(['ci', 'up'])}",
             "CREATE FUNCTION gt(text, text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT greatest($1, $2)'", "CREATE AGGREGATE mx(text) (SFUNC = gt, STYPE = text)",
             "CREATE FUNCTION eqs(text, text) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT $1 = $2'", "CREATE FUNCTION eqp(x text, y text) RETURNS boolean LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN x = y; END'"]
        for t in T:
            c = [r.choice(COLLS) for _ in range(5)]
            ty = [r.choice(["text", "text", "text", "varchar", "varchar(4)", "char(3)"]) for _ in range(3)]
            col = lambda x: f" COLLATE {x}" if x else ""
            cols = f"a {ty[0]}{col(c[0])}, b {ty[1]}{col(c[1])}, c {ty[2]}{col(c[2])}, d dt, n name, ar text[]{col(c[3])}, i int"
            parted = r.random() < .25
            o.append(f"CREATE TABLE {t} ({cols}){r.choice([' PARTITION BY HASH (i)', ' PARTITION BY RANGE (a)', ' PARTITION BY LIST (i)']) if parted else ''}")
            if parted:
                o.append(f"CREATE TABLE {t}_d PARTITION OF {t} {'FOR VALUES WITH (MODULUS 1, REMAINDER 0)' if 'HASH' in o[-1] else 'DEFAULT'}")
                if "RANGE" in o[-2]:
                    o.append(f"CREATE TABLE {t}_1 PARTITION OF {t} FOR VALUES FROM ('A') TO ('b')")
            w = "ARRAY[" + ", ".join(f"'{x}'" for x in WORDS) + "]"
            k = len(WORDS)
            o.append(f"INSERT INTO {t} SELECT nullif(({w})[1 + i * 5 % {k}], ''), ({w})[1 + i * 7 % {k}], ({w})[1 + i * i % {k}], ({w})[1 + i * 11 % {k}], ({w})[1 + i % {k}], ARRAY[({w})[1 + i % {k}], ({w})[1 + i * 5 % {k}]], i % 5 FROM generate_series(1, {r.choice([4, 12, 30, 60])}) i")
            for _ in range(r.choice([0, 1, 2, 3])):
                x = r.choice(TEXTS)
                o.append(f"CREATE INDEX ON {t}{r.choice(['', '', ' USING hash'])} ({r.choice([x, f'{x} COLLATE {r.choice(EXPL)}', f'(lower({x}))', '(' + G(r, s).text(['q'], 1).replace('q.', '') + ')', 'n'])})")
            if r.random() < .6:
                o.append(f"ANALYZE {t}")
        return o


class G:
    def __init__(s, r, sc):
        s.r = r

    def col(s, rel):
        return f"{s.r.choice(rel)}.{s.r.choice(TEXTS + 'abc')}"

    def word(s):
        return "'" + s.r.choice(WORDS) + "'"

    def text(s, rel, deep=2):
        """An expression of a string type over the relations."""
        r = s.r
        x = r.random()
        if deep <= 0 or x < .45:
            return s.col(rel)
        d = deep - 1
        if x < .55:
            return f"({s.text(rel, d)} COLLATE {r.choice(EXPL)})"
        if x < .62:
            return f"CASE WHEN {s.cond(rel, d)} THEN {s.text(rel, d)} ELSE {s.text(rel, d)} END"
        if x < .69:
            return f"CASE {s.text(rel, d)} WHEN {s.word()} THEN {s.text(rel, d)} {r.choice(['', 'ELSE ' + s.word()])} END"
        if x < .75:
            return f"coalesce({s.text(rel, d)}, {r.choice([s.word(), s.text(rel, d)])})"
        if x < .79:
            return f"nullif({s.text(rel, d)}, {r.choice([s.word(), s.text(rel, d)])})"
        if x < .84:
            return f"{r.choice(['greatest', 'least'])}({s.text(rel, d)}, {r.choice([s.word(), s.text(rel, d)])})"
        if x < .90:
            return f"({s.text(rel, d)})::{r.choice(['text', 'varchar', 'name', 'dt', 'varchar(2)', 'char(3)'])}"
        if x < .94:
            return r.choice(["lower({})", "upper({})", "({} || '')", "substr({}, 1, 2)", "initcap({})", "trim({})"]).format(s.text(rel, d))
        if x < .97:
            return r.choice(["{0}.n", "{0}.ar[1]", "(ROW({0}.a, {0}.b)).f1", "({0}).b"][:2] + ["({0}).b"]).format(r.choice(rel))
        return f"(SELECT {r.choice(['min', 'max', 'mx'])}(s.{r.choice(TEXTS)}) FROM {r.choice(T)} s WHERE s.i = {r.choice(rel)}.i)"

    def other(s, rel, deep):
        return s.word() if s.r.random() < .4 else s.text(rel, deep)

    def words(s, rel, deep):
        return ", ".join(s.other(rel, deep) if s.r.random() < .4 else s.word() for _ in range(s.r.choice([1, 2, 2, 3])))

    def cond(s, rel, deep=2):
        r = s.r
        x = r.random()
        d = deep - 1
        a = s.text(rel, d)
        if x < .34:
            return f"{a} {r.choice(CMP)} {s.other(rel, d)}"
        if x < .42:
            return f"{a} {r.choice(['', 'NOT '])}IN ({s.words(rel, d)})"
        if x < .50:
            return f"{a} {r.choice(CMP)} {r.choice(['ANY', 'ANY', 'ALL'])} ({r.choice([f'ARRAY[{s.words(rel, d)}]', f'{r.choice(rel)}.ar', f'ARRAY[{s.words(rel, d)}]::name[]', f'ARRAY[{s.words(rel, d)}]::text[]'])})"
        if x < .56:
            return f"{a} IS {r.choice(['', 'NOT '])}DISTINCT FROM {s.other(rel, d)}"
        if x < .61:
            return f"{a} BETWEEN {r.choice(['', 'SYMMETRIC '])}{s.other(rel, d)} AND {s.other(rel, d)}"
        if x < .68:
            return f"({a}, {s.text(rel, d)}) {r.choice(CMP)} ({s.other(rel, d)}, {s.other(rel, d)})"
        if x < .73:
            return f"CASE {a} WHEN {s.other(rel, d)} THEN true WHEN {s.word()} THEN false END"
        if x < .78:
            return f"{r.choice(['eqs', 'eqp'])}({a}, {s.other(rel, d)})"
        if x < .84:
            y = r.choice(rel)
            return r.choice([f"{y}.ar {r.choice(['@>', '<@', '&&', '=', '<'])} ARRAY[{s.words(rel, d)}]{r.choice(['', '::text[]'])}", f"array_position({y}.ar, {s.word()}) = 1", f"array_remove({y}.ar, {s.word()}) = {y}.ar", f"width_bucket({a}, ARRAY['a', 'b']) = 1"])
        if x < .93 and deep > 0:
            q = r.choice(T)
            return r.choice([f"{a} {r.choice(['', 'NOT '])}IN (SELECT s.{r.choice(TEXTS)} FROM {q} s{r.choice(['', ' WHERE ' + s.cond(['s'], d)])})",
                             f"{r.choice(['', 'NOT '])}EXISTS (SELECT 1 FROM {q} s WHERE {a} = s.{r.choice(TEXTS)}{r.choice(['', ' AND ' + s.cond(['s'], d)])})",
                             f"{a} {r.choice(CMP)} (SELECT {r.choice(['min', 'max'])}(s.{r.choice(TEXTS)}) FROM {q} s)"])
        if x < .97 and deep > 0:
            return f"({s.cond(rel, d)} {r.choice(['AND', 'OR'])} {s.cond(rel, d)})"
        return f"{r.choice(rel)}.i {r.choice(['<', '>'])} 2"

    def query(s, area):
        r = s.r
        x = r.random()
        n = r.choice([1, 1, 1, 2, 2, 3])
        rel = [f"r{k}" for k in range(n)]
        frm = f"{r.choice(T)} r0"
        for k in range(1, n):
            y, z = rel[k], r.choice(rel[:k])
            on = [f"{r.choice([s.text([z], 1), s.col([z])])} = {r.choice([s.text([y], 1), s.col([y])])}" for _ in range(r.choice([1, 1, 2]))] + ([s.cond(rel[:k + 1], 1)] if r.random() < .3 else [])
            frm += f" {r.choice(['JOIN', 'JOIN', 'LEFT JOIN', 'RIGHT JOIN', 'FULL JOIN' if len(on) == 1 else 'JOIN'])} {r.choice(T)} {y} ON {' AND '.join(on)}"
        w = [s.cond(rel) for _ in range(r.choice([0, 1, 1, 2]))]
        where = f" WHERE {' AND '.join(w)}" if w else ""
        e = s.text(rel)
        ordered = False
        # (Of values that are equal under a collation, which one comes out isn't settled: what is compared is counted, or made one case.)
        if x < .35:
            q = f"SELECT count(*) FROM {frm}{where}"
        elif x < .50:
            q = f"SELECT r0.i, {s.cond(rel)} FROM {frm}{where}"
        elif x < .62:
            q, ordered = f"SELECT lower({e} COLLATE \"C\") FROM {frm}{where} ORDER BY {e}{r.choice(['', ' DESC', ' NULLS FIRST'])}", False
            if n == 1 or r.random() < .5:
                q = f"SELECT array_agg(k) FROM (SELECT dense_rank() OVER (ORDER BY {e}) k FROM {frm}{where} ORDER BY 1) q"
        elif x < .72:
            q = f"SELECT count(*), sum(k), max(k) FROM (SELECT count(*) k FROM {frm}{where} GROUP BY {e}{r.choice(['', ', ' + s.text(rel, 1)])}{r.choice(['', ' HAVING ' + r.choice(['min', 'max', 'mx']) + '(' + s.col(rel) + ') > ' + s.word()])}) q"
        elif x < .80:
            q = f"SELECT count(DISTINCT {e}), count(DISTINCT {s.text(rel, 1)}) FILTER (WHERE {s.cond(rel, 1)}) FROM {frm}{where}"
        elif x < .88:
            q = f"SELECT count(*) FROM (SELECT {e} FROM {frm}{where} {r.choice(['UNION', 'EXCEPT', 'INTERSECT', 'UNION ALL', 'EXCEPT ALL'])} SELECT {s.text(['x'])} FROM {r.choice(T)} x) q"
        elif x < .94:
            q = f"SELECT count(*) FROM (SELECT {e} v FROM {frm}{where}) q WHERE q.v {r.choice(CMP)} {s.word()}"
        elif x < .97:
            q = f"SELECT count(*) FROM (SELECT DISTINCT ON ({e}) 1 FROM {frm}{where}) q"
        else:
            q = f"SELECT (SELECT count(*) FROM {r.choice(T)} s WHERE s.{r.choice(TEXTS)} {r.choice(CMP)} {s.text(rel, 1)}) FROM {frm}{where}"
        return Query(q, [], {area}, ordered)
