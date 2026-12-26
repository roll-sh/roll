"""Random schemas and queries (shares nothing with tools/random-joins.py).

Schema(rng).ddl() -> list of statements; G(rng, schema).query(area) -> Query.
A Query's text holds parameters as \x01k\x02; Query.render(values) puts literals in,
Query.prepared() puts $n in. Every LIMIT, row_number() etc. is under a total order, so rows are
determined up to equal values' spelling (1.0 / 1.00, 'a' / 'A' under a nondeterministic
collation), which run.py keeps in a bucket of its own.
"""
import re

FAM = {
    "num": ["int2", "int4", "int8", "numeric", "numeric(8,2)", "float4", "float8", "dpos", "dnum"],
    "str": ["text", "varchar(12)", "char(4)", "name", "dtext"],
    "ci": ['text COLLATE ci', 'varchar(12) COLLATE ci'],
    "icu": ['text COLLATE "en-x-icu"'],
    "dt": ["date", "timestamp", "timestamptz"],
    "enum": ["mood"], "bool": ["bool"], "uuid": ["uuid"], "arr": ["int4[]"], "pay": ["text"],
}
PARAM = {"num": ["int4", "int4", "int8", "int2", "numeric", "float8"], "str": ["text", "text", "varchar"], "ci": ["text"],
         "icu": ["text"], "dt": ["date", "timestamp", "timestamptz"], "enum": ["mood"], "bool": ["bool"], "uuid": ["uuid"], "arr": ["int4[]"], "pay": ["text"]}
WORDS = ["a", "b", "A", "ab", "abc", "", "a ", "B", " a", "k1", "k2", "K1", "k3", "z"]
INTS = ("int2", "int4", "int8", "dpos")
ORDERED = ("num", "str", "icu", "dt")
SETS = ["enable_hashjoin", "enable_mergejoin", "enable_nestloop", "enable_seqscan", "enable_indexscan", "enable_bitmapscan",
        "enable_material", "enable_memoize", "enable_hashagg", "enable_indexonlyscan", "enable_sort", "enable_incremental_sort",
        "enable_self_join_elimination", "enable_group_by_reordering", "enable_presorted_aggregate", "enable_distinct_reordering"]


def value(r, fam, ty, d):
    """A random value's text (no quotes)."""
    if fam == "num":
        v = r.randrange(d)
        if ty and not ty.startswith(INTS) and r.random() < .25:
            return f"{v}.5"
        return str(v)
    if fam in ("str", "ci", "icu"):
        w = r.choice(WORDS) if r.random() < .45 else f"k{r.randrange(d)}"
        return w[:4] if ty and ty.startswith("char") else w
    if fam == "dt":
        day = r.randrange(min(d, 90))
        s = f"2024-{1 + day // 28:02d}-{1 + day % 28:02d}"
        return s if ty == "date" else s + (" 12:00:00" if r.random() < .15 else " 00:00:00")
    if fam == "enum":
        return r.choice(["sad", "ok", "happy"])
    if fam == "bool":
        return r.choice(["t", "f"])
    if fam == "uuid":
        return f"00000000-0000-0000-0000-{r.randrange(min(d, 12)):012d}"
    return "{" + ",".join(str(r.randrange(3)) for _ in range(r.randrange(3))) + "}"


def quote(v):
    return "NULL" if v is None else "'" + v.replace("'", "''") + "'"


class Table:
    def __init__(s, name, cols, n, kind="table"):
        s.name, s.cols, s.n, s.kind = name, cols, n, kind  # cols: [(name, fam, type)]
        s.uniq = set()


class Schema:
    def __init__(s, r):
        s.r, s.tables, s.out = r, [], []
        s.make()

    def columns(s, key=None):
        r = s.r
        c = [("rid", "num", "int4"), ("n1", "num", key or r.choice(["int4", "int4", "int8", "int2"] + FAM["num"])),
             ("n2", "num", r.choice(["int4", "int8"] + FAM["num"])), ("s1", "str", r.choice(FAM["str"])), ("d1", "dt", r.choice(FAM["dt"]))]
        for name, fam, p in (("n3", "num", .5), ("s2", "str", .4), ("i1", "ci", .4), ("i2", "icu", .25), ("d2", "dt", .3), ("e1", "enum", .3), ("b1", "bool", .4), ("u1", "uuid", .25), ("a1", "arr", .2)):
            if r.random() < p:
                c.append((name, fam, r.choice(FAM[fam])))
        c.append(("p", "pay", "text"))
        head, tail = c[:1], c[1:]
        if r.random() < .5:
            r.shuffle(tail)
        return head + tail

    def rows(s, t, first, n, d):
        r, rows = s.r, []
        nulls = {c: r.choice([0, 0, .1, .2, .5]) for c, _, _ in t.cols}
        pool = {c: r.sample(range(max(n * 2, 8)), n) if c in t.uniq else None for c, _, _ in t.cols}
        for i in range(n):
            v = []
            for c, fam, ty in t.cols:
                if c == "rid":
                    v.append(str(first + i))
                elif c == "p":
                    v.append(quote(f"{t.name}.{first + i}"))
                elif pool[c] is not None:
                    x = pool[c][i]
                    v.append(quote(str(x) if fam == "num" else f"k{x}" if fam in ("str", "ci", "icu") else f"{2024 + x // 336}-{1 + x // 28 % 12:02d}-{1 + x % 28:02d}"))
                elif r.random() < nulls[c]:
                    v.append("NULL")
                else:
                    v.append(quote(value(r, fam, ty, d[c])))
            rows.append("(" + ", ".join(v) + ")")
        return rows

    def fill(s, t, into=None):
        r, o = s.r, s.out
        d = {c: r.choice([3, 8, 8, 30, 80]) for c, _, _ in t.cols}
        rows = s.rows(t, 1, t.n, d)
        state = r.choice(["analyzed", "analyzed", "vacuumed", "vacuumed", "never", "stale"])
        cut = max(1, len(rows) // 8) if state == "stale" else len(rows)
        if rows[:cut]:
            o.append(f"INSERT INTO {into or t.name} VALUES " + ", ".join(rows[:cut]))
        if state in ("analyzed", "stale"):
            o.append(f"ANALYZE {t.name}")
        if rows[cut:]:
            o.append(f"INSERT INTO {into or t.name} VALUES " + ", ".join(rows[cut:]))
        if r.random() < .3:
            o.append(f"DELETE FROM {t.name} WHERE rid % {r.choice([3, 7, 10])} = 0")
        if state == "vacuumed":
            o.append(f"VACUUM ANALYZE {t.name}")
        t.state = state

    def indexes(s, t):
        r, o = s.r, s.out
        cols = [c for c in t.cols if c[0] not in ("p",)]
        for k in range(r.choice([0, 1, 1, 2, 3])):
            nm = f"{t.name}_x{k}"
            c = r.sample(cols, r.choice([1, 1, 2, 2, 3]))
            ds = [r.choice(["", "", " DESC", " NULLS FIRST", " DESC NULLS LAST"]) for _ in c]
            what = ", ".join(x[0] + y for x, y in zip(c, ds))
            x = r.random()
            if x < .12:
                what = r.choice(["(n1 + 0)", "(n2 * 2)", "lower(s1::text)", "(n1 + n2)", "(coalesce(n2, 0))"]) + r.choice(["", ", " + c[0][0]])
            tail = f" INCLUDE ({r.choice(['p', 'n2', 's1'])})" if r.random() < .2 else ""
            if r.random() < .18:
                tail += " WHERE " + r.choice(["n1 IS NOT NULL", "n1 > 3", "n2 = 1", "s1 IS NULL", "n2 IS NOT NULL", "n1 < 20"])
            o.append(f"CREATE INDEX {nm} ON {t.name} ({what}){tail}")
        if r.random() < .12 and t.kind == "table" and t.n > 3:
            # An invalid unique index: the build fails on the duplicates (both servers must say so).
            o.append(f"CREATE UNIQUE INDEX CONCURRENTLY {t.name}_bad ON {t.name} (n2)")
        if r.random() < .15 and t.kind == "table":
            o.append(f"CREATE UNIQUE INDEX {t.name}_part ON {t.name} (n1) WHERE n1 > 1000")

    def make(s):
        r, o = s.r, s.out
        s.tz = r.choice(["UTC", "UTC", "America/New_York"])
        o += ["CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
              "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')", "CREATE DOMAIN dpos AS int4 CHECK (VALUE >= 0)",
              "CREATE DOMAIN dnum AS numeric", "CREATE DOMAIN dtext AS text"]
        sizes = [0, 1, 3, 9, 15, 25, 25, 40, 40, 60, 90, 140]
        for i in range(8):
            t = Table(f"t{i}", s.columns(), r.choice(sizes) if i else 40)
            cons = []
            x = r.random()
            cn = {c: (f, ty) for c, f, ty in t.cols}
            if x < .5:
                t.uniq.add("n1")
                cons.append(r.choice(["PRIMARY KEY (n1)", "PRIMARY KEY (n1)", "UNIQUE (n1)", "UNIQUE (n1) DEFERRABLE", "PRIMARY KEY (n1) DEFERRABLE INITIALLY DEFERRED"]))
            elif x < .7:
                t.uniq.add("n1")
                cons.append(r.choice(["PRIMARY KEY (n1, n2)", "UNIQUE (n2, n1)", "UNIQUE NULLS NOT DISTINCT (n1, s1)"]))
                if "PRIMARY" in cons[0]:
                    t.uniq.add("n2")
            if r.random() < .25 and cn["s1"][1] in ("text", "varchar(12)", "name", "dtext"):
                t.uniq.add("s1")
                cons.append("UNIQUE (s1)")
            if r.random() < .15:
                t.uniq.add("d1")
                cons.append("UNIQUE (d1)")
            if r.random() < .3:
                cons.append("UNIQUE (rid)" + r.choice(["", "", " DEFERRABLE"]))
            o.append(f"CREATE TABLE {t.name} (" + ", ".join([f"{c} {ty}" + (" NOT NULL" if c == "rid" else "") for c, _, ty in t.cols] + cons) + ")")
            if r.random() < .5:
                s.indexes(t)
                s.fill(t)
            else:
                s.fill(t)
                s.indexes(t)
            s.tables.append(t)
        # Two tables partitioned alike (partitionwise joins), a third otherwise.
        kind = r.choice(["range", "range", "list", "hash"])
        kty = r.choice(["int4", "int4", "int8"])
        for i in range(3):
            if i == 2:
                kind = r.choice(["range", "list", "hash"])
            t = Table(f"q{i}", s.columns(kty), r.choice([5, 20, 40, 120]), "part")
            key = r.random() < .5
            if key:
                t.uniq.add("n1")
            o.append(f"CREATE TABLE {t.name} (" + ", ".join(f"{c} {ty}" for c, _, ty in t.cols) + (", PRIMARY KEY (n1)" if key else "") + f") PARTITION BY {kind} (n1)")
            if kind == "range":
                b = [5, 20] if i < 2 or r.random() < .5 else [8, 40]
                o += [f"CREATE TABLE q{i}a PARTITION OF q{i} FOR VALUES FROM (MINVALUE) TO ({b[0]})", f"CREATE TABLE q{i}b PARTITION OF q{i} FOR VALUES FROM ({b[0]}) TO ({b[1]})"]
                o.append(f"CREATE TABLE q{i}c PARTITION OF q{i} " + ("DEFAULT" if i == 2 or not key or r.random() < .3 else f"FOR VALUES FROM ({b[1]}) TO (MAXVALUE)"))
                if o[-1].endswith("(MAXVALUE)"):
                    pass
            elif kind == "list":
                o += [f"CREATE TABLE q{i}a PARTITION OF q{i} FOR VALUES IN (0, 1, 2, 3)", f"CREATE TABLE q{i}b PARTITION OF q{i} FOR VALUES IN (4, 5, 6, 7, 8)", f"CREATE TABLE q{i}c PARTITION OF q{i} DEFAULT"]
            else:
                o += [f"CREATE TABLE q{i}{'abc'[k]} PARTITION OF q{i} FOR VALUES WITH (MODULUS 3, REMAINDER {k})" for k in range(3)]
            if kind == "range" and o[-1].endswith("(MAXVALUE)"):
                s.nonull = True
            s.indexes(t)
            s.fill(t)
            s.tables.append(t)
        t = Table("h0", s.columns(), r.choice([3, 20, 40]), "inh")
        o.append(f"CREATE TABLE h0 (" + ", ".join(f"{c} {ty}" for c, _, ty in t.cols) + ")")
        o.append("CREATE TABLE h1 (extra int DEFAULT 5) INHERITS (h0)")
        s.fill(t)
        d = {c: 8 for c, _, _ in t.cols}
        o.append(f"INSERT INTO h1 ({', '.join(c for c, _, _ in t.cols)}) VALUES " + ", ".join(s.rows(t, 1001, 12, d)))
        o.append("CREATE INDEX h1_n1 ON h1 (n1)")
        if r.random() < .5:
            o.append("ANALYZE h0")
        s.tables.append(t)
        # Views.
        g = G(r, s)
        a, b = r.sample(s.tables, 2)
        cn = [x[0] for x in a.cols]
        o.append(f"CREATE VIEW v0 AS SELECT {', '.join('a.' + c for c in cn if c != 'p')}, b.p FROM {a.name} a LEFT JOIN {b.name} b ON a.n2 = b.n1")
        v0 = Table("v0", [x for x in a.cols if x[0] != "p"] + [("p", "pay", "text")], a.n, "view")
        o.append(f"CREATE VIEW v1 AS SELECT n1, max(rid) AS rid, count(*) AS n2, min(s1::text) AS s1, max(d1) AS d1, max(p) AS p FROM {b.name} GROUP BY n1")
        v1 = Table("v1", [("n1", "num", None), ("rid", "num", "int4"), ("n2", "num", "int8"), ("s1", "str", "text"), ("d1", "dt", None), ("p", "pay", "text")], b.n, "view")
        c = r.choice(s.tables[:8])
        o.append(f"CREATE VIEW v2 AS SELECT rid, n1, n2, s1::text AS s1, d1::date AS d1, p FROM {a.name} UNION ALL SELECT rid, n2, n1, s1::text, d1::date, p FROM {c.name}")
        v2 = Table("v2", [("rid", "num", "int4"), ("n1", "num", None), ("n2", "num", None), ("s1", "str", "text"), ("d1", "dt", "date"), ("p", "pay", "text")], a.n + c.n, "view")
        s.tables += [v0, v1, v2]

    def ddl(s):
        return s.out


class Rel:
    def __init__(s, alias, cols):
        s.alias, s.cols = alias, cols

    def of(s, fam):
        return [(f"{s.alias}.{c}", f, t) for c, f, t in s.cols if f == fam]


class Query:
    def __init__(s, text, params, tags, ordered, dml=None):
        s.text, s.params, s.tags, s.ordered, s.dml = text, params, tags, ordered, dml

    def render(s, which=0):
        return re.sub("\x01(\\d+)\x02", lambda m: s.lit(int(m[1]), which), s.text)

    def lit(s, k, which):
        ty, vals = s.params[k]
        return f"{quote(vals[which])}::{ty}"

    def prepared(s):
        """Text with $n, and the parameters used, in $n's order."""
        used = []

        def sub(m):
            k = int(m[1])
            if k not in used:
                used.append(k)
            return f"${used.index(k) + 1}::{s.params[k][0]}"

        return re.sub("\x01(\\d+)\x02", sub, s.text), used


class G:
    def __init__(s, r, schema):
        s.r, s.sc = r, schema

    # -- small things
    def ch(s, p):
        return s.r.random() < p

    def alias(s, pre="r"):
        s.n += 1
        return f"{pre}{s.n}"

    def lit(s, fam, ty=None):
        r = s.r
        t = r.choice(PARAM[fam])
        d = r.choice([3, 8, 8, 30])
        v = [value(r, fam, t, d) for _ in range(2)]
        if s.par and s.ch(.6) and len(s.params) < 5:
            if s.ch(.04):
                v[1] = None
            s.params.append((t, v))
            return f"\x01{len(s.params) - 1}\x02"
        if fam == "num" and s.ch(.7):
            return v[0]
        if fam in ("str", "ci", "icu") and s.ch(.7):
            return quote(v[0])
        return f"{quote(v[0])}::{t}"

    def fams(s, rels):
        return {f for x in rels for _, f, _ in x.cols if f != "pay"}

    def col(s, rels, fam=None):
        """A column (expression, fam, type) of `rels`; None if there is none of the family."""
        if fam is None:
            fam = s.r.choice(["num", "num", "num", "str", "dt"] + sorted(s.fams(rels)))
        c = [x for y in rels for x in y.of(fam)]
        if not c:
            return None
        if fam == s.focus and s.ch(.75):
            f = [x for x in c if x[0].split(".")[-1] in ("n1", "s1", "d1")]
            c = f or c
        return s.r.choice(c)

    def anycol(s, rels):
        """Some column, whatever `rels` has."""
        return s.col(rels) or s.r.choice([(f"{x.alias}.{c}", "str" if f == "pay" else f, t) for x in rels for c, f, t in x.cols])

    def wrap(s, c):
        """Sometimes an expression over the column."""
        x, fam, ty = c
        if not s.ch(s.pwrap):
            return c
        r = s.r
        if fam == "num":
            o = [(f"({x} + 0)", None), (f"({x} * 2)", None), (f"abs({x})", ty), (f"coalesce({x}, {r.randrange(9)})", None), (f"{x}::int8", "int8"), (f"{x}::numeric", "numeric"),
                 (f"{x}::float8", "float8"), (f"(CASE WHEN {x} > 3 THEN {x} END)", ty), (f"nullif({x}, 1)", ty), (f"({x} + 1)", None)]
        elif fam == "str":
            o = [(f"lower({x}::text)", "text"), (f"({x} || 'x')", "text"), (f"{x}::text", "text"), (f"coalesce({x}, 'a')", None), (f"nullif({x}, 'a')", ty), (f"{x}::varchar", "varchar")]
        elif fam == "dt":
            o = [(f"({x} + interval '1 day')", None), (f"{x}::date", "date"), (f"coalesce({x}, '2024-01-02')", ty)]
        elif fam == "bool":
            o = [(f"(NOT {x})", "bool"), (f"coalesce({x}, false)", "bool")]
        else:
            o = [(f"coalesce({x}, {x})", ty)]
        e, t = r.choice(o)
        return e, fam, t

    def tie(s, rels):
        """A total order over the rows of `rels`."""
        o = []
        for x in rels:
            names = {c for c, _, _ in x.cols}
            if x.base and "rid" in names:
                o += [f"{x.alias}.rid", f"{x.alias}.p"]
            else:
                for c, f, _ in x.cols:
                    o.append(f'{x.alias}.{c}::text COLLATE "C"' if f in ("ci", "icu") else f"{x.alias}.{c}")
        return ", ".join(o)

    # -- predicates
    def cmp(s, a, b, op=None):
        x, y = a[0], b[0]
        r = s.r
        if op is None:
            op = r.choices(["=", "IS NOT DISTINCT FROM", "<", "<=", ">", "<>", "IS DISTINCT FROM"], [90, 2, 2, 1, 2, 1, 1])[0]
        if op in ("<", "<=", ">") and a[1] not in ORDERED:
            op = "="
        if {a[1], b[1]} == {"str", "ci"} or {a[1], b[1]} == {"str", "icu"}:
            y += ' COLLATE "C"' if s.ch(.5) else " COLLATE ci"
        return f"{x} {op} {y}"

    def eq(s, l, r, op=None):
        both = sorted(s.fams(l) & s.fams(r))
        if not both:
            return "true"
        fam = s.focus if s.focus in both and s.ch(.75) else s.r.choice([f for f in both if f in ("num", "str", "dt")] * 3 + [f for f in both if f != "bool"] or both)
        a, b = s.wrap(s.col(l, fam)), s.wrap(s.col(r, fam))
        if fam == "str" and "ci" in s.fams(r) and s.ch(.06):
            b = s.col(r, "ci")
        if s.ch(.5):
            a, b = b, a
        return s.cmp(a, b, op)

    def const(s, rels):
        r = s.r
        c = s.wrap(s.anycol(rels))
        x, fam, ty = c
        k = r.random()
        if k < .5:
            return f"{x} = {s.lit(fam)}"
        if k < .60:
            return f"{x} IS {r.choice(['', 'NOT '])}NULL"
        if k < .68:
            return f"{x} {r.choice(['', '', 'NOT '])}IN ({', '.join(s.lit(fam) for _ in range(r.choice([1, 2, 3])))})"
        if k < .72:
            return f"{x} IS {r.choice(['', 'NOT '])}DISTINCT FROM {s.lit(fam)}"
        if k < .75 and fam in ("num", "str"):
            t = "text" if fam == "str" else "int4"
            return f"{x}{'::text' if fam == 'str' else ''} = ANY (ARRAY[{', '.join(quote(value(r, fam, t, 8)) for _ in range(3))}]::{t}[])"
        if k < .80 and fam == "bool":
            return x
        if k < .84 and fam == "str":
            return f"{x}::text LIKE {r.choice(['', '', ''])}'{r.choice(['a%', 'k%', '%1', 'k_', 'ab%'])}'"
        if fam in ORDERED:
            if k < .9:
                return f"{x} BETWEEN {s.lit(fam)} AND {s.lit(fam)}"
            return f"{x} {r.choice(['<', '<=', '>', '>='])} {s.lit(fam)}"
        return f"{x} = {s.lit(fam)}"

    def row_cmp(s, l, r_):
        a = [s.col(l, "num"), s.col(l, "str" if s.ch(.4) else "num")]
        if None in a:
            return None
        b = [s.col(r_, x[1]) for x in a]
        if None in b:
            return None
        return f"({a[0][0]}, {a[1][0]}) {s.r.choice(['=', '=', '=', '<', '>=', '<>'])} ({b[0][0]}, {b[1][0]})"

    def subpred(s, rels, outer, depth):
        """A predicate with a sub-select, correlated or not, over `rels`."""
        r = s.r
        s.tags.add("sublink")
        x = r.random()
        up = outer + rels
        corr = s.ch(.7)
        if x < .36:
            q, _ = s.select(depth + 1, up, [None], corr=True, simple=True)
            return f"{r.choice(['', '', 'NOT ', 'NOT '])}EXISTS ({q})"
        c = s.wrap(s.anycol(rels))
        if x < .66:
            if s.ch(.2):
                a, b = s.col(rels, "num"), s.col(rels, r.choice(["num", "str", "dt"]))
                if a and b:
                    q, _ = s.select(depth + 1, up, [a[1], b[1]], corr=corr)
                    return f"({a[0]}, {b[0]}) {r.choice(['', '', 'NOT '])}IN ({q})"
            q, _ = s.select(depth + 1, up, [c[1]], corr=corr)
            return f"{c[0]} {r.choice(['', '', 'NOT '])}IN ({q})"
        if c[1] not in ORDERED:
            c = s.col(rels, "num")
            if not c:
                return s.const(rels)
        if x < .82:
            q, _ = s.select(depth + 1, up, [c[1]], corr=corr)
            return f"{c[0]} {r.choice(['=', '=', '<', '>=', '<>'])} {r.choice(['ANY', 'ALL', 'ANY'])} ({q})"
        q = s.scalar(rels, outer, depth, c[1])
        return f"{c[0]} {r.choice(['=', '=', '<', '>=', '<>'])} ({q})"

    def scalar(s, rels, outer, depth, fam):
        """A sub-select of one row at most, of a family."""
        s.tags.add("scalar")
        r = s.r
        frm, inner = s.tree(r.choice([1, 1, 1, 2]), outer + rels, depth + 1)
        w = [s.eq(inner, rels if rels and s.ch(.85) else (outer or rels))]
        if s.ch(.2):
            w.append(s.const(inner))
        c = s.col(inner, fam)
        e = c[0] if c else f"NULL::{FAM[fam][0]}"
        if s.ch(.7) or fam not in ORDERED:
            if fam == "num" and s.ch(.5):
                e = r.choice([f"count({e})", "count(*)", f"sum({e})", f"count(DISTINCT {e})"])
            elif fam in ORDERED or fam == "pay":
                e = f"{r.choice(['min', 'max'])}({e}{'::text' if fam in ('str',) else ''})"
            else:
                return f"SELECT {e} FROM {frm} WHERE {' AND '.join(w)} ORDER BY {s.tie(inner)} LIMIT 1"
            if s.ch(.15):
                e = f"coalesce({e}, NULL)"
            return f"SELECT {e} FROM {frm} WHERE {' AND '.join(w)}"
        return f"SELECT {e} FROM {frm} WHERE {' AND '.join(w)} ORDER BY {s.tie(inner)} LIMIT 1"

    def pred(s, rels, outer, depth):
        r, x = s.r, s.r.random()
        if x < s.psub and depth < 2:
            return s.subpred(rels, outer, depth)
        if x < s.psub + .06 and len(rels) > 1:
            return s.row_cmp(rels[:1], rels[1:]) or s.const(rels)
        if x < s.psub + .13:
            a, b = s.const(rels), s.const(rels) if s.ch(.6) or len(rels) < 2 else s.eq(rels[:-1], rels[-1:])
            return f"({a} OR {b})"
        if x < s.psub + .16:
            return f"NOT ({s.const(rels)})"
        if x < s.psub + .28 and len(rels) > 1:
            i = r.randrange(1, len(rels))
            return s.eq(rels[:i], rels[i:])
        return s.const(rels)

    # -- FROM
    def rel(s, outer, depth, lateral=None):
        """One FROM item: (text, [Rel])."""
        r, x = s.r, s.r.random()
        if x < s.pplain or depth >= 3:
            if s.last and s.ch(.18):
                t = s.last
            else:
                t = r.choice(s.sc.tables)
                if t.n > 60 and s.ch(.5):
                    t = r.choice(s.sc.tables)
            s.last = t if t.kind == "table" else s.last
            a = s.alias()
            q = Rel(a, t.cols)
            q.base = t.kind != "view"
            only = "ONLY " if t.kind == "inh" and s.ch(.2) else ""
            return f"{only}{t.name} {a}", [q]
        a = s.alias("s")
        y = r.random()
        if y < .1:
            s.tags.add("function")
            q = Rel(a, [("n1", "num", "int4")])
            q.base = False
            return f"generate_series({r.randrange(3)}, {r.randrange(2, 12)}) {a}(n1)", [q]
        if y < .2:
            s.tags.add("values")
            rows = ", ".join("(" + ", ".join("NULL" if s.ch(.15) else quote(value(r, f, None, 8)) + "::" + t for f, t in (("num", "int4"), ("str", "text"), ("dt", "date"), ("str", "text"))) + ")" for _ in range(r.choice([1, 2, 4])))
            q = Rel(a, [("n1", "num", "int4"), ("s1", "str", "text"), ("d1", "dt", "date"), ("p", "pay", "text")])
            q.base = False
            return f"(VALUES {rows}) {a}(n1, s1, d1, p)", [q]
        if y < .32 and s.ctes:
            c = r.choice(s.ctes)
            q = Rel(a, c[1])
            q.base = False
            return f"{c[0]} {a}", [q]
        if y < .47:
            q, cols = s.setop(depth + 1, outer)
        else:
            q, cols = s.select(depth + 1, outer, None)
        s.tags.add("subquery")
        x = Rel(a, cols)
        x.base = False
        return f"({q}) {a}", [x]

    def lateral(s, left, outer, depth):
        """A LATERAL sub-select over the relations `left`."""
        s.tags.add("lateral")
        r, a = s.r, s.alias("l")
        arr = s.col(left, "arr")
        if arr and s.ch(.2):
            q = Rel(a, [("n1", "num", "int4")])
            q.base = False
            return f"LATERAL unnest({arr[0]}) {a}(n1)", [q]
        q, cols = s.select(depth + 1, outer + left, None, corr=True, limit=.35)
        x = Rel(a, cols)
        x.base = False
        return f"LATERAL ({q}) {a}", [x]

    def tree(s, m, outer, depth):
        """A join tree of `m` items: (text, rels)."""
        r = s.r
        if m == 1:
            return s.rel(outer, depth)
        i = r.choice([m - 1, m - 1, r.randint(1, m - 1)])
        l, la = s.tree(i, outer, depth)
        kind = r.choices(["JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN", "CROSS JOIN"], s.kinds)[0]
        if m - i == 1 and kind in ("JOIN", "LEFT JOIN") and depth < 2 and s.ch(s.plat):
            t, ra = s.lateral(la, outer, depth)
            on = "true" if s.ch(.7) else s.eq(la, ra)
            return f"{l} {kind} {t} ON {on}", la + ra
        ri, ra = s.tree(m - i, outer, depth)
        if m - i > 1:
            ri = f"({ri})"
        if kind == "CROSS JOIN":
            return f"{l} CROSS JOIN {ri}", la + ra
        if len(la) == 1 and len(ra) == 1 and s.ch(.1):
            both = [c for c in ("n1", "n2", "s1", "d1") if all(c in [y[0] for y in x.cols] for x in (la[0], ra[0]))]
            if both:
                s.tags.add("using")
                k = r.sample(both, r.choice([1, 1, min(2, len(both))]))
                j = s.alias("j")
                f = {c: (fam, ty) for c, fam, ty in la[0].cols}
                q = Rel(j, [(c, f[c][0], None) for c in k])
                q.base = False
                return f"{l} {kind} {ri} USING ({', '.join(k)}) AS {j}", la + ra + [q]
        full = kind == "FULL JOIN"
        c = [s.eq(la, ra, "=" if full else None)] if full or s.ch(.95) else []
        while s.ch(.13):
            c.append(s.eq(la, ra, "=" if full else None))
        if not full:
            if s.ch(.12):
                c.append(s.const(la if s.ch(.5) else ra))
            if s.ch(.05):
                c.append(s.row_cmp(la, ra) or "true")
            if depth < 2 and s.ch(s.ponsub):
                s.tags.add("on-sublink")
                c.append(s.subpred(la + ra if s.ch(.4) else ra, outer, depth))
            if s.ch(.05):
                c.append(f"({s.const(la + ra)} OR {s.eq(la, ra)})")
        return f"{l} {kind} {ri} ON {' AND '.join(c) or 'true'}", la + ra

    # -- SELECT
    def out(s, rels, fam, outer, depth):
        """An output column of a family (None: any, mostly the payload)."""
        r = s.r
        if fam is None:
            if s.ch(.5):
                p = [x for y in rels for x in y.of("pay")]
                if p:
                    return r.choice(p)
            if depth < 2 and s.ch(s.pselsub):
                s.tags.add("select-sublink")
                f = r.choice(["num", "num", "pay", "str", "dt"])
                return f"({s.scalar(rels, outer, depth, f)})", f, None
            if s.ch(.05):
                x = s.const(rels)
                return f"({x})", "bool", "bool"
            c = s.anycol(rels)
            return s.wrap(c)
        if fam == "pay":
            p = [x for y in rels for x in y.of("pay")]
            return r.choice(p) if p else ("NULL::text", "pay", "text")
        c = s.col(rels, fam)
        return s.wrap(c) if c else (s.lit(fam) if s.ch(.3) else f"NULL::{FAM[fam][0]}", fam, None)

    def agg(s, rels):
        r = s.r
        x = r.random()
        if x < .25:
            e = ("count(*)", "num", "int8")
        else:
            c = s.wrap(s.anycol(rels))
            if x < .45:
                e = (f"count({c[0]})", "num", "int8")
            elif x < .55:
                e = (f"count(DISTINCT {c[0]})", "num", "int8")
            elif x < .7 and c[1] == "num":
                e = (f"sum({c[0]})", "num", None)
            elif x < .85 and c[1] in ORDERED:
                e = (f"{r.choice(['min', 'max'])}({c[0]}{'::text' if c[1] == 'str' else ''})", c[1], None)
            else:
                p = [x for y in rels for x in y.of("pay")]
                if p:
                    v = r.choice(p)[0]
                    e = r.choice([(f"max({v})", "pay", "text"), (f"min({v})", "pay", "text"), (f"string_agg({v}, ',' ORDER BY {v})", "pay", "text")])
                else:
                    e = ("count(*)", "num", "int8")
        if s.ch(.08):
            return f"{e[0]} FILTER (WHERE {s.const(rels)})", e[1], e[2]
        return e

    def select(s, depth, outer, want, corr=False, simple=False, limit=.06, m=None, top=False):
        """A SELECT; `want`: its output families, None: some columns of its own choice."""
        r = s.r
        m = m or r.choice([1, 1, 1, 2, 2, 3] if depth else s.sizes)
        frm, rels = s.tree(m, outer, depth)
        w = []
        if m > 1 and s.ch(.08) and depth < 2 and not top:
            more, b = s.rel(outer, depth)
            w.append(s.eq(rels, b))
            frm, rels = f"{frm}, {more}", rels + b
        if corr and outer:
            up = outer[-1:] if s.ch(.6) else outer
            w.append(s.eq(rels, up))
            if s.ch(.15):
                w.append(s.eq(rels, outer))
        for p in s.wheres:
            if s.ch(p):
                w.append(s.pred(rels, outer, depth))
        where = " WHERE " + " AND ".join(w) if w else ""
        if simple:
            return f"SELECT {r.choice(['1', '1', '*' if False else 'NULL'])} FROM {frm}{where}", []
        names = None
        if want is None:
            fams = [r.choice(["num", "num", "str", "dt", None]) for _ in range(r.choice([1, 2, 3]))] + ["pay"]
            names = {}
        else:
            fams = want
        k = r.random()
        cols, tail, head = [], "", ""
        if k < s.pplainsel or simple:
            cols = [s.out(rels, f, outer, depth) for f in fams]
        elif k < s.pplainsel + .16:
            s.tags.add("group")
            keys = [s.wrap(s.anycol(rels)) for _ in range(r.choice([1, 1, 2, 3]))]
            keys = list({x[0]: x for x in keys}.values())
            sets = ""
            if s.ch(.2):
                s.tags.add("grouping-sets")
                ks = [x[0] for x in keys]
                sets = r.choice([f"ROLLUP ({', '.join(ks)})", f"CUBE ({', '.join(ks)})", f"GROUPING SETS (({', '.join(ks)}), ({ks[0]}), ())"])
            for f in fams:
                c = [x for x in keys if x[1] == f or f is None]
                if c and s.ch(.6):
                    cols.append(r.choice(c))
                else:
                    a = s.agg(rels)
                    for _ in range(8):
                        if f in (None, a[1]):
                            break
                        a = s.agg(rels)
                    if f not in (None, a[1]):
                        a = (f"count(*)", "num", "int8") if f == "num" else (f"NULL::{'text' if f == 'pay' else FAM[f][0]}", f, None)
                    cols.append(a)
            tail = f" GROUP BY {sets or ', '.join(x[0] for x in keys)}"
            if s.ch(.25):
                s.tags.add("having")
                tail += " HAVING " + r.choice(["count(*) > 1", f"{keys[0][0]} IS NOT NULL", "count(*) = 1", s.const([Rel1(keys)]) if False else "count(*) < 5"])
        elif k < s.pplainsel + .23 and want is None:
            s.tags.add("agg")
            cols = [s.agg(rels) for _ in fams]
        elif k < s.pplainsel + .31:
            s.tags.add("distinct")
            cols = [s.out(rels, f, outer, 9) for f in fams]
            head = "DISTINCT "
        elif k < s.pplainsel + .37:
            s.tags.add("distinct-on")
            cols = [s.out(rels, f, outer, 9) for f in fams]
            on = s.anycol(rels)
            if on[1] in ORDERED or on[1] in ("bool", "enum", "uuid"):
                head = f"DISTINCT ON ({on[0]}) "
                tail = f" ORDER BY {on[0]}{r.choice(['', ' DESC'])}, {s.tie(rels)}"
        elif k < s.pplainsel + .46:
            s.tags.add("window")
            cols = [s.out(rels, f, outer, 9) for f in fams]
            part = s.anycol(rels)[0]
            pay = [x for y in rels for x in y.of("pay")]
            n = s.col(rels, "num")
            o = [("row_number() OVER ({P}ORDER BY {T})", "num"), ("count(*) OVER (PARTITION BY {K})", "num"), ("rank() OVER (PARTITION BY {K} ORDER BY {T})", "num")]
            if n:
                o += [(f"sum({n[0]}) OVER (PARTITION BY {{K}})", "num"), (f"rank() OVER (ORDER BY {n[0]})", "num"), (f"sum({n[0]}) OVER (ORDER BY {n[0]})", "num")]
            if pay:
                o += [(f"lag({pay[0][0]}) OVER ({{P}}ORDER BY {{T}})", "pay"), (f"first_value({pay[0][0]}) OVER (PARTITION BY {{K}} ORDER BY {{T}})", "pay")]
            for i, f in enumerate(fams):
                c = [x for x in o if f in (None, x[1])]
                if c and (i == 0 or s.ch(.5)):
                    e, g = r.choice(c)
                    cols[i] = (e.format(K=part, T=s.tie(rels), P=r.choice(["", f"PARTITION BY {part} "])), g, None)
        else:
            cols = [s.out(rels, f, outer, depth) for f in fams]
        lim = ""
        if not tail and not head and depth and s.ch(limit) and "group" not in s.tags:
            s.tags.add("limit")
            if not any("(" in c[0] and re.match(r"(count|sum|min|max|string_agg)\(", c[0]) for c in cols):
                lead = s.col(rels)
                lead = f"{lead[0]}{r.choice(['', ' DESC', ' NULLS FIRST'])}, " if lead and lead[1] in ORDERED and s.ch(.7) else ""
                lim = f" ORDER BY {lead}{s.tie(rels)} LIMIT {r.choice([1, 1, 2, 3, 10])}" + (f" OFFSET {r.choice([1, 2])}" if s.ch(.15) else "")
        if names is not None:
            res, used = [], {"num": 0, "str": 0, "dt": 0, "pay": 0}
            pre = {"num": "n", "str": "s", "dt": "d", "pay": "p"}
            for i, c in enumerate(cols):
                f = c[1]
                if f in used:
                    used[f] += 1
                    nm = "p" if f == "pay" and used[f] == 1 else f"{pre[f]}{used[f]}"
                else:
                    nm = f"x{i}"
                res.append((nm, f, c[2]))
            lst = ", ".join(f"{c[0]} AS {n[0]}" for c, n in zip(cols, res))
        else:
            res = [(f"c{i}", c[1], c[2]) for i, c in enumerate(cols)]
            lst = ", ".join(c[0] for c in cols)
        s.rels = rels
        return f"SELECT {head}{lst} FROM {frm}{where}{tail}{lim}", res

    def setop(s, depth, outer, want=None):
        s.tags.add("setop")
        r = s.r
        fams = want or [r.choice(["num", "num", "str", "dt"]) for _ in range(r.choice([1, 2]))] + ["pay"]
        parts = [s.select(depth + 1, outer, fams, limit=0)[0] for _ in range(r.choice([2, 2, 3]))]
        parts = [f"({x})" if " ORDER BY " in x or s.ch(.2) else x for x in parts]
        q = parts[0]
        for x in parts[1:]:
            q += f" {r.choice(['UNION ALL', 'UNION ALL', 'UNION', 'INTERSECT', 'EXCEPT', 'INTERSECT ALL', 'EXCEPT ALL'])} {x}"
        n, cols = {"num": 0, "str": 0, "dt": 0, "pay": 0}, []
        for f in fams:
            n[f] = n.get(f, 0) + 1
            cols.append(({"num": "n", "str": "s", "dt": "d", "pay": "p"}[f] + ("" if f == "pay" and n[f] == 1 else str(n[f])), f, None))
        # (Columns named through an outer select: the first branch's names may differ.)
        a = s.alias("o")
        return f"SELECT * FROM ({q}) {a}({', '.join(c[0] for c in cols)})", cols

    # -- a whole query
    def begin(s, area):
        r = s.r
        s.n, s.params, s.tags, s.last, s.ctes = 0, [], set(), None, []
        s.par = s.ch(.35)
        s.focus = r.choice(["num", "num", "num", "str", "dt", None])
        s.kinds = r.choice([[45, 35, 8, 9, 3], [80, 15, 2, 2, 1], [20, 50, 15, 14, 1]])
        if area == "classes":
            s.pwrap, s.psub, s.pplain, s.plat, s.ponsub, s.pselsub = r.choice([0, 0, .15]), r.choice([.05, .3]), .985, .03, .01, .02
            s.sizes, s.pplainsel = [3, 3, 4, 4, 5, 6], .74
            s.wheres = (.5, .15, .05)
        else:
            s.pwrap, s.psub, s.pplain, s.plat, s.ponsub, s.pselsub = r.choice([.03, .15]), r.choice([.15, .4]), r.choice([.6, .85]), r.choice([.05, .3]), r.choice([.02, .15]), r.choice([.05, .3])
            s.sizes, s.pplainsel = [1, 2, 2, 3, 3, 4], .45
            s.wheres = (.45, .15, .05)

    def query(s, area):
        r = s.r
        s.begin(area)
        if area == "dml":
            return s.dml()
        head = ""
        if area == "constructs" and s.ch(.22):
            s.tags.add("cte")
            for _ in range(r.choice([1, 1, 2])):
                nm = s.alias("c")
                if s.ch(.2):
                    s.tags.add("recursive")
                    t, u = r.choice(s.sc.tables[:12]), r.choice(s.sc.tables[:12])
                    q = f"SELECT x.n1::int8, 0 FROM {t.name} x WHERE x.n1 < 6 {r.choice(['UNION', 'UNION'])} SELECT y.n2::int8, z.n2 + 1 FROM {nm} z {r.choice(['JOIN', 'JOIN', 'LEFT JOIN'])} {u.name} y ON y.n1 = z.n1 WHERE z.n2 < 3"
                    s.ctes.append((nm, [("n1", "num", "int8"), ("n2", "num", "int4")]))
                    head += (", " if head else "") + f"{nm}(n1, n2) AS ({q})"
                else:
                    q, cols = s.select(1, [], None) if s.ch(.8) else s.setop(1, [])
                    head += (", " if head else "") + f"{nm} AS {r.choice(['', '', 'MATERIALIZED ', 'NOT MATERIALIZED '])}({q})"
                    s.ctes.append((nm, cols))
            head = f"WITH {'RECURSIVE ' if 'recursive' in s.tags else ''}{head} "
        if area == "constructs" and s.ch(.1):
            q, cols = s.setop(0, [])
        else:
            q, cols = s.select(0, [], [None] * r.choice([1, 1, 2, 2, 3, 4]), top=True)
        ordered = False
        if " ORDER BY " not in q.rsplit(")", 1)[-1] and s.ch(.12) and "distinct-on" not in s.tags:
            o = ", ".join(f"{i + 1}{r.choice(['', '', ' DESC', ' NULLS FIRST'])}" for i in range(len(cols)))
            if not any(c[1] in ("ci", "icu") for c in cols):
                q += " ORDER BY " + o
                ordered = True
                if s.ch(.4):
                    q += f" LIMIT {r.choice([1, 5, 20])}" + (f" OFFSET {r.randrange(4)}" if s.ch(.3) else "")
                    s.tags.add("top-limit")
        return Query(head + q, s.params, s.tags, ordered)

    def dml(s):
        r = s.r
        t = r.choice(s.sc.tables[:12])
        a = "x"
        x = Rel(a, t.cols)
        x.base = True
        m = r.choice([1, 1, 2, 2, 3])
        k = r.random()
        ret = f" RETURNING {a}.rid, {a}.p, {a}.n1"
        s.par = False
        if k < .3:
            s.tags.add("update")
            frm, rels = s.tree(m, [], 1)
            w = [s.eq([x], rels, "=")] + [s.pred([x] + rels, [], 0) for p in (.5, .2) if s.ch(p)]
            sets = r.choice(["p = x.p || '!'", "p = 'new'", "p = x.p || '!', d1 = NULL" if "d1" not in t.uniq else "p = NULL", f"p = ({s.scalar([x], [], 1, 'pay')})"])
            if s.ch(.15) and t.kind != "part":
                sets += ", n1 = x.n1 + 1000"
            q = f"UPDATE {t.name} {a} SET {sets} FROM {frm} WHERE {' AND '.join(w)}{ret}"
        elif k < .55:
            s.tags.add("delete")
            frm, rels = s.tree(m, [], 1)
            w = [s.eq([x], rels, "=")] + [s.pred([x] + rels, [], 0) for p in (.5, .2) if s.ch(p)]
            q = f"DELETE FROM {t.name} {a} USING {frm} WHERE {' AND '.join(w)}{ret}"
        elif k < .65:
            s.tags.add("dml-sub")
            w = [s.subpred([x], [], 0)] + [s.pred([x], [], 0) for p in (.4,) if s.ch(p)]
            q = r.choice([f"DELETE FROM {t.name} {a} WHERE ", f"UPDATE {t.name} {a} SET p = 'u' WHERE "]) + " AND ".join(w) + ret
        elif k < .85:
            s.tags.add("merge")
            sq, cols = s.select(1, [], None)
            b = Rel("s", cols)
            b.base = False
            num = b.of("num")
            on = s.eq([x], [b], "=")
            if num and s.ch(.7):
                on = f"x.{r.choice(['n1', 'n1', 'n2'])} = {num[0][0]}"
                if s.ch(.7):
                    key = num[0][0].split(".")[1]
                    sq = f"SELECT DISTINCT ON ({key}) * FROM ({sq}) d ORDER BY {key}, " + ", ".join(f'd.{c}::text COLLATE "C"' for c, _, _ in cols)
            if s.ch(.2):
                on += " AND " + s.const([x, b])
            acts = []
            if s.ch(.8):
                acts.append(f"WHEN MATCHED{' AND ' + s.const([x]) if s.ch(.4) else ''} THEN {r.choice(['DELETE', 'UPDATE SET p = s.p', 'UPDATE SET p = x.p || 1', 'DO NOTHING'])}")
            if s.ch(.6):
                n = num[0][0] if num else "7"
                acts.append(f"WHEN NOT MATCHED{' AND ' + s.const([b]) if s.ch(.4) else ''} THEN " + r.choice(["DO NOTHING", f"INSERT (rid, n1, n2, p) VALUES (7000, {n} + 2000, 1, s.p)"]))
            if s.ch(.35) or not acts:
                acts.append(f"WHEN NOT MATCHED BY SOURCE{' AND ' + s.const([x]) if s.ch(.4) else ''} THEN {r.choice(['DELETE', 'UPDATE SET p = 0::text'])}")
            q = f"MERGE INTO {t.name} {a} USING ({sq}) s ON {on} {' '.join(acts)} RETURNING merge_action(), x.rid, x.p"
        elif k < .95:
            s.tags.add("insert-select")
            frm, rels = s.tree(m + 1, [], 1)
            w = [s.pred(rels, [], 0) for p in (.6, .2) if s.ch(p)]
            n = (s.col(rels, "num") or ("5",))[0]
            pay = [z for y in rels for z in y.of("pay")]
            q = f"INSERT INTO {t.name} (rid, n1, n2, p) SELECT 8000 + row_number() OVER (ORDER BY {s.tie(rels)}), 3000 + row_number() OVER (ORDER BY {s.tie(rels)}), {n}::int4 % 100, {pay[0][0] if pay else 'NULL'} FROM {frm}{' WHERE ' + ' AND '.join(w) if w else ''} RETURNING rid, n1, n2, p"
        else:
            s.tags.add("dml-cte")
            c = r.choice([f"DELETE FROM {t.name} WHERE {s.const([Rel(t.name, t.cols)])} RETURNING *", f"UPDATE {t.name} SET p = 'w' WHERE {s.const([Rel(t.name, t.cols)])} RETURNING *"])
            d = Rel("d", t.cols)
            d.base = True
            frm, rels = s.tree(m, [], 1)
            q = f"WITH d AS ({c}) SELECT d.rid, d.p, {s.out(rels, None, [], 9)[0]} FROM d {r.choice(['JOIN', 'LEFT JOIN', 'FULL JOIN'])} ({frm}) ON {s.eq([d], rels, '=')}" if len(rels) > 1 else f"WITH d AS ({c}) SELECT d.rid, d.p, {s.out(rels, None, [], 9)[0]} FROM d {r.choice(['JOIN', 'LEFT JOIN', 'FULL JOIN'])} {frm} ON {s.eq([d], rels, '=')}"
        return Query(q, [], s.tags, False, dml=f"SELECT * FROM {t.name}")


def settings(r):
    o = ["RESET ALL"]
    for x in r.sample(SETS, r.choice([0, 1, 1, 2, 3, 4])):
        o.append(f"SET {x} = off")
    if r.random() < .25:
        o.append("SET work_mem = '64kB'")
    if r.random() < .35:
        o += ["SET parallel_setup_cost = 0", "SET parallel_tuple_cost = 0", "SET min_parallel_table_scan_size = 0", "SET min_parallel_index_scan_size = 0", "SET max_parallel_workers_per_gather = 2"]
    else:
        o.append("SET max_parallel_workers_per_gather = 0")
    if r.random() < .15:
        o.append("SET join_collapse_limit = 1")
    if r.random() < .15:
        o.append("SET from_collapse_limit = 1")
    if r.random() < .3:
        o += ["SET enable_partitionwise_join = on", "SET enable_partitionwise_aggregate = on"]
    return o
