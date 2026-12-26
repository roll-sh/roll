"""What gen.py never makes (tools/farm/coverage.py says what that is); run.py's areas beside gen.py's:

  types   every common type, through the functions, operators, casts and aggregates 18.6's own catalog lists for it: in select
          lists and conditions, grouped, sorted, joined, by every kind of index
  nodes   Tid and Tid Range Scans, BitmapAnd, row locks, set-returning functions in a select list, ROWS FROM, JSON_TABLE,
          XMLTABLE, WITH TIES, SEARCH and CYCLE, every window frame, transition tables, generated columns, ON CONFLICT

The catalog is read from 18.6 when the first schema is made, sorted, so a seed is the same wherever 18.6 is the same.
"""
import collections, os
from gen import Query, quote

# type: values that show something (no quotes; None is NULL anyway)
VALUES = {
    "int2": ["0", "1", "-1", "2", "7", "32767", "-32768"], "int4": ["0", "1", "2", "3", "-1", "-7", "10", "2147483647", "-2147483648"], "int8": ["0", "1", "-1", "5", "4294967296", "9223372036854775807"],
    "numeric": ["0", "1", "1.0", "1.50", "-2.5", "0.001", "123456789.987654321", "NaN", "Infinity", "1e10"], "float4": ["0", "1", "-1.5", "0.1", "1e10", "NaN", "-Infinity"], "float8": ["0", "1", "2.5", "-0", "0.1", "1e100", "NaN", "Infinity"],
    "text": ["", "a", "A", "ab", "abc", "a b", " x ", "é", "zß", "12", "-3.5", "a%b", "a_b", "Hello World", "2024-02-29", "{1,2}", "true"], "varchar": ["", "a", "B", "abc", "a ", "12"], "bpchar": ["", "a", "a  ", "abc", "Z"], "name": ["a", "pg_class", "A b"],
    "bytea": ["", "\\x00", "\\x0102", "\\xff", "abc"], "bool": ["t", "f"],
    "date": ["2024-01-01", "2024-02-29", "1999-12-31", "0044-03-15 BC", "infinity", "2024-03-31"], "time": ["00:00", "12:30:15.123456", "23:59:59", "24:00"], "timetz": ["00:00+00", "12:30:15+02", "23:59:59-05"],
    "timestamp": ["2024-01-01 00:00", "2024-02-29 23:59:59.999999", "1970-01-01", "infinity", "2024-03-31 02:30"], "timestamptz": ["2024-01-01 00:00+00", "2024-03-31 01:30+00", "2024-10-27 00:30+00", "1970-01-01 00:00+00", "-infinity"],
    "interval": ["0", "1 day", "-1 month", "1 year 2 mons 3 days 04:05:06.7", "36:00", "30 days", "1 mon -30 days"], "uuid": ["00000000-0000-0000-0000-000000000000", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", "ffffffff-ffff-4fff-bfff-ffffffffffff"],
    "json": ["null", "1", "\"a\"", "[1, 2, 2]", "{\"a\": 1, \"b\": [1, null], \"a\": 2}", "{}", "[]", "{\"a\": {\"b\": \"c\"}}"], "jsonb": ["null", "1", "1.0", "\"a\"", "[1, 2, 2]", "{\"a\": 1, \"b\": [1, null]}", "{}", "[]", "{\"a\": {\"b\": \"c\"}}", "true", "[{\"a\": 1}, {\"a\": 2}]"],
    "jsonpath": ["$", "$.a", "$.b[*]", "$[*] ? (@ > 1)", "$.a.b", "lax $[0]", "strict $.a", "$.**", "$.b.size()", "$.a.type()"],
    "inet": ["10.0.0.1", "10.0.0.0/8", "192.168.1.5/24", "::1", "2001:db8::/32", "0.0.0.0/0"], "cidr": ["10.0.0.0/8", "192.168.1.0/24", "::/0", "10.1.2.3/32"], "macaddr": ["08:00:2b:01:02:03", "00:00:00:00:00:00", "ff:ff:ff:ff:ff:ff"],
    "bit": ["1", "0"], "varbit": ["", "1", "101", "0001", "11111111"], "money": ["0", "1.23", "-5", "1000000.01"],
    "int4range": ["empty", "[1,5)", "[1,1]", "(,3)", "[3,)", "(,)", "[2,9)"], "int8range": ["empty", "[1,5)", "(,3)"], "numrange": ["empty", "[1,5)", "[1.0,1.0]", "(0.5,2.5]", "(,)"], "daterange": ["empty", "[2024-01-01,2024-02-01)", "[2024-01-15,)"],
    "tsrange": ["empty", "[2024-01-01,2024-02-01)", "(,2024-01-15]"], "int4multirange": ["{}", "{[1,3),[5,8)}", "{[1,)}", "{(,)}"], "nummultirange": ["{}", "{[1,2],[3,4)}"], "datemultirange": ["{}", "{[2024-01-01,2024-01-10)}"],
    "int4[]": ["{}", "{1}", "{1,2,2,NULL}", "{{1,2},{3,4}}", "[0:1]={5,6}"], "text[]": ["{}", "{a,b}", "{NULL,\"\"}", "{\"a b\",a}"], "numeric[]": ["{}", "{1.0,2.50}"],
    "point": ["(0,0)", "(1,2)", "(-1.5,3)"], "box": ["(1,1),(0,0)", "(3,4),(1,2)"], "circle": ["<(0,0),1>", "<(1,2),0>"], "lseg": ["[(0,0),(1,1)]", "[(0,1),(1,0)]"], "path": ["[(0,0),(1,1),(2,0)]", "((0,0),(1,1),(2,0))"], "polygon": ["((0,0),(1,1),(2,0))", "((0,0),(0,4),(4,4),(4,0))"],
    "tsvector": ["", "a:1 b:2,3A", "'fat' 'rat'", "cat:3B dog:5"], "tsquery": ["a", "a & b", "a | !b", "a <-> b", "'fat':*", "!c"], "pg_lsn": ["0/0", "16/B374D848"], "oid": ["0", "1", "4294967295"], "xml": ["<a/>", "<a b=\"c\">d</a>", "text"], "mood": ["low", "ok", "high"],
}
INDEXED = {"btree": "int2 int4 int8 numeric float4 float8 text varchar bpchar name bytea bool date time timetz timestamp timestamptz interval uuid jsonb inet cidr macaddr varbit money int4range numrange daterange int4multirange int4[] text[] tsvector pg_lsn oid mood".split(),
           "hash": "int4 int8 numeric float8 text bpchar bytea bool date time timestamp timestamptz interval uuid jsonb inet macaddr int4range int4[] mood".split(), "gin": "jsonb int4[] text[] numeric[] tsvector".split(),
           "gist": "int4range int8range numrange daterange tsrange int4multirange point box circle polygon tsvector inet".split(), "spgist": "text int4range numrange point box inet".split(), "brin": "int4 int8 numeric float8 text date timestamp timestamptz uuid inet int4range oid".split()}
INDEXED["gist"].remove("inet")  # (No default operator class.)
ORDERED = [t for t in INDEXED["btree"] if t != "mood"] + ["mood"]
# Functions that read the clock, the session or the server, take or make too much, or answer by chance.
NOT = """repeat|lpad|rpad|power|pow|exp|numeric_power|factorial|.*random.*|setseed|now|clock_timestamp|statement_timestamp|transaction_timestamp|timeofday|current_.*|age|session_user|user|getpgusername|version|inet_client.*|inet_server.*|pg_.*|has_.*|row_security_active|
to_reg.*|.*regclass.*|.*_to_xml.*|query_.*|table_.*|cursor_.*|schema_.*|database_.*|lo_.*|lo|txid.*|xid.*|.*uuidv.*|gen_.*|obj_description|col_description|shobj_description|format_type|currval|nextval|lastval|setval|set_config|binary_upgrade.*|brin_.*|gin_.*|ts_debug|ts_stat|ts_parse|ts_token_type|
.*_support|.*selectivity.*|.*sel|.*joinsel|.*typmod.*|unique_key_recheck|array_shuffle|array_sample|array_fill|suppress_redundant.*|amvalidate|get_.*|convert.*|encode_.*|make_interval|loread|be_.*|hash.*extended|jsonb_path.*_tz|ts_rewrite|icu_unicode_version|unicode_version|getdatabaseencoding|parse_ident|statement_.*|mxid.*|to_char|has_any.*|array_subscript.*|jsonb_subscript.*|raw_array.*|is_normalized|normalize|unicode_assigned|generate_series.*|nameconcatoid|acl.*|makeaclitem|satisfies_hash_partition|json_populate.*|jsonb_populate.*|json_to_record.*|jsonb_to_record.*|.*fdw_validator|to_ascii""".replace("\n", "")
CATALOG, KEYWORDS = None, set()
# Functions the engine doesn't have (tools/farm/functions.py lists them), or is known to answer otherwise: one find, not a thousand.
MISSING = {l.split()[0] for f in ("missing-functions.txt", "known-functions.txt") for l in open(os.path.join(os.path.dirname(os.path.abspath(__file__)), f)) if l.strip() and not l.startswith("#")}


def catalog():
    """{"functions": {result type: [(name, argument types)]}, "operators": .., "casts": .., "aggregates": [..], "srf": [..]} of the types above."""
    global CATALOG
    if CATALOG:
        return CATALOG
    from pgc import Conn
    c = Conn(int(os.environ["RANDOM_QUERIES_PG"]))
    ty = "(SELECT oid, CASE WHEN typname LIKE '\\_%' THEN substr(typname, 2) || '[]' ELSE typname END AS t FROM pg_type WHERE typnamespace = 'pg_catalog'::regnamespace)"
    ask = lambda q: [tuple(x) for x in c.simple(q)[0][1]]
    args = f"(SELECT string_agg(y.t, ' ' ORDER BY a.n) FROM unnest(p.proargtypes) WITH ORDINALITY a(o, n) JOIN {ty} y ON y.oid = a.o)"
    fs = ask(f"SELECT p.proname, {args}, r.t, p.prokind, p.proretset FROM pg_proc p JOIN {ty} r ON r.oid = p.prorettype LEFT JOIN pg_description d ON d.objoid = p.oid AND d.classoid = 'pg_proc'::regclass "
             f"WHERE p.pronamespace = 'pg_catalog'::regnamespace AND p.pronargs BETWEEN 1 AND 4 AND p.provariadic = 0 AND p.prokind IN ('f', 'a') AND NOT EXISTS (SELECT FROM pg_aggregate WHERE aggfnoid = p.oid AND aggkind <> 'n') AND p.provolatile IN ('i', 's') AND p.proname !~ '^({NOT})$' "
             "AND coalesce(d.description, '') !~ '^(implementation of|I/O|less-equal|internal|aggregate|window|hash$|sort)|support|estimat|selectiv|transition|serial|final' ORDER BY 1, 2, 3")
    os_ = ask(f"SELECT o.oprname, l.t, r.t, x.t FROM pg_operator o JOIN {ty} l ON l.oid = oprleft JOIN {ty} r ON r.oid = oprright JOIN {ty} x ON x.oid = oprresult WHERE oprnamespace = 'pg_catalog'::regnamespace AND oprname NOT IN ('^', '<<', '~~*', '!~~*') OR oprname = '<<' AND l.t IN ('inet', 'int4range', 'numrange', 'box', 'point') ORDER BY 1, 2, 3")
    cs = ask(f"SELECT s.t, t.t FROM pg_cast k JOIN {ty} s ON s.oid = castsource JOIN {ty} t ON t.oid = casttarget WHERE castsource <> casttarget ORDER BY 1, 2")
    keys = ask("SELECT word FROM pg_get_keywords() WHERE catcode <> 'U'")
    c.close()
    KEYWORDS.update(x for x, in keys)
    out = dict(functions=collections.defaultdict(list), operators=collections.defaultdict(list), casts=collections.defaultdict(list), aggregates=[], srf=[])
    for name, a, r, kind, many in fs:
        a = a.split()
        if not set(a) <= VALUES.keys() or name in MISSING:
            continue
        if kind == "a":
            out["aggregates"].append((name, a, r))
        elif many == "t":
            out["srf"].append((name, a, r))
        elif r in VALUES and not (r == "polygon" and "circle" in a):
            out["functions"][r].append((name, a))
    for name, a, b, r in os_:
        if {a, b, r} <= VALUES.keys():
            out["operators"][r].append((name, a, b))
    for a, b in cs:
        if {a, b} <= VALUES.keys() and (a, b) != ("circle", "polygon"):  # (Sines: the last digit is the C library's.)
            out["casts"][b].append(a)
    CATALOG = out
    return out


def sql(ty):
    return {"bit": "bit(1)", "bpchar": "char(4)", "mood": "mood"}.get(ty, ty)


def lit(r, ty):
    return f"{quote(r.choice(VALUES[ty]))}::{ty if ty != 'bpchar' else 'bpchar'}"


class Schema:
    def __init__(s, r):
        s.r, s.tz = r, r.choice(["UTC", "Europe/Budapest", "America/New_York"])
        catalog()
        tys, s.tables, s.out = list(VALUES), {}, []
        for t in ("a1", "a2"):
            s.tables[t] = [(f"c{i}", ty) for i, ty in enumerate(r.sample(tys, r.choice([5, 7, 9])))]
        # (A join needs a type both have.)
        shared = r.choice(ORDERED)
        for t in s.tables:
            s.tables[t].append(("k", shared))

    def ddl(s):
        r = s.r
        o = ["DO $$ BEGIN EXECUTE format('ALTER DATABASE %I SET extra_float_digits = 0', current_database()); END $$", "CREATE TYPE mood AS ENUM ('low', 'ok', 'high')"]
        for t, cols in s.tables.items():
            o.append(f"CREATE TABLE {t} (rid int PRIMARY KEY, {', '.join(f'{c} {sql(ty)}' for c, ty in cols)})")
            n = r.choice([6, 20, 60])
            o.append(f"INSERT INTO {t} VALUES " + ", ".join(f"({i}, {', '.join('NULL' if r.random() < .12 else quote(r.choice(VALUES[ty])) for _, ty in cols)})" for i in range(1, n + 1)))
            for k in range(r.choice([0, 1, 2, 4])):
                c, ty = r.choice(cols)
                how = [m for m, l in INDEXED.items() if ty in l]
                if how:
                    o.append(f"CREATE INDEX {t}_i{k} ON {t} USING {r.choice(how)} ({c})")
            if r.random() < .8:
                o.append(f"ANALYZE {t}")
        # Bigger tables for `nodes`, with an index of every kind that a bitmap can come from.
        n = r.choice([300, 2000, 5000])
        o += ["CREATE TABLE b1 (rid int PRIMARY KEY, x int, y int, z int, s text, j jsonb, g int GENERATED ALWAYS AS (x * 2 + y) STORED, v int GENERATED ALWAYS AS (x - y) VIRTUAL)",
              f"INSERT INTO b1 SELECT i, i * 7 % 50, i * 11 % 40, CASE WHEN i % 13 <> 0 THEN i % 100 END, 'w' || i % 31, jsonb_build_object('a', i % 5, 'b', jsonb_build_array(i % 3, i % 4)) FROM generate_series(1, {n}) i",
              "CREATE TABLE b2 (rid int GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, x int UNIQUE, y int, t text DEFAULT 'd')", "INSERT INTO b2 (x, y) SELECT i * 3 % 101, i % 7 FROM generate_series(1, 60) i",
              "CREATE TABLE edge (a int, b int, w int)", "INSERT INTO edge SELECT i % 9, i * 5 % 11, i FROM generate_series(1, 22) i", "CREATE TABLE log (n int, q text)"]
        o += [f"CREATE INDEX ON b1 {x}" for x in r.sample(["(x)", "(y)", "(z)", "(s)", "USING gin (j)", "USING brin (rid)", "USING hash (x)", "(x, y)", "(g)", "(s text_pattern_ops)", "(y) INCLUDE (z)", "(z DESC NULLS LAST)", "((x + y))"], r.choice([3, 5, 7]))]
        o += ["CREATE FUNCTION tt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF TG_OP = 'DELETE' THEN INSERT INTO log SELECT count(*), 'd' || coalesce(sum(o.y), 0) FROM o; ELSE INSERT INTO log SELECT count(*), TG_OP || coalesce(sum(n.y), 0) || coalesce(max(n.t), '-') FROM n; END IF; RETURN NULL; END $$",
              "CREATE TRIGGER t1 AFTER INSERT ON b2 REFERENCING NEW TABLE AS n FOR EACH STATEMENT EXECUTE FUNCTION tt()", "CREATE TRIGGER t2 AFTER UPDATE ON b2 REFERENCING NEW TABLE AS n FOR EACH STATEMENT EXECUTE FUNCTION tt()",
              "CREATE TRIGGER t3 AFTER DELETE ON b2 REFERENCING OLD TABLE AS o FOR EACH STATEMENT EXECUTE FUNCTION tt()", "VACUUM ANALYZE b1", "ANALYZE b2"]
        return o


class G:
    def __init__(s, r, sc):
        s.r, s.sc, s.cat = r, sc, catalog()

    def query(s, area):
        s.tags = {area}
        return s.types() if area == "types" else s.nodes()

    # -- types
    def expr(s, ty, cols, d):
        """An expression of type `ty` over `cols`: [(name, type)]."""
        r, here = s.r, [c for c, t in cols if t == ty]
        x = r.random()
        if d <= 0 or x < .15:
            return r.choice(here) if here and r.random() < .85 else lit(r, ty)
        ways = [w for w in ("functions", "functions", "operators", "operators", "casts") if s.cat[w].get(ty)]
        if x < .22 or not ways:
            k = r.randrange(4)
            a = lambda: s.expr(ty, cols, d - 1)
            if k == 0:
                return f"coalesce({a()}, {a()})"
            if k == 1:
                return f"CASE WHEN {s.expr('bool', cols, d - 1)} THEN {a()} ELSE {a()} END"
            if ty in ORDERED:
                return f"nullif({a()}, {a()})" if k == 2 else f"{r.choice(['greatest', 'least'])}({a()}, {a()})"
            return a()
        w = r.choice(ways)
        # (What is asked of a column's own type comes up more: most of the catalog isn't about the types at hand.)
        have = {t for _, t in cols}
        best = lambda l, of: r.choice([y for y in l if have & set(of(y))] or l) if r.random() < .8 else r.choice(l)
        if w == "casts":
            a = best(s.cat[w][ty], lambda y: [y])
            return f"({s.expr(a, cols, d - 1)})::{ty}"
        if w == "operators":
            op, a, b = best(s.cat[w][ty], lambda y: y[1:])
            return f"({s.expr(a, cols, d - 1)} {op} {s.expr(b, cols, d - 1)})"
        name, args = best(s.cat[w][ty], lambda y: y[1])
        return f"{quoted(name)}({', '.join(s.expr(a, cols, d - 1) for a in args)})"

    def cond(s, cols):
        r, x = s.r, s.r.random()
        c, ty = r.choice(cols)
        if x < .35 and ty in ORDERED:
            return f"{c} {r.choice(['=', '<', '<=', '>', '>=', '<>'])} {lit(r, ty)}"
        if x < .45 and ty in ORDERED:
            return f"{c} IN ({lit(r, ty)}, {lit(r, ty)})"
        if x < .5:
            return f"{c} IS {r.choice(['', 'NOT '])}NULL"
        return s.expr("bool", cols, 2)

    def types(s):
        r = s.r
        t = r.choice(["a1", "a2"])
        cols = s.sc.tables[t]
        w = f" WHERE {s.cond(cols)}" if r.random() < .6 else ""
        some = lambda: s.expr(r.choice(cols)[1] if r.random() < .6 else r.choice(list(VALUES)), cols, r.choice([1, 2, 2, 3]))
        x = r.random()
        if x < .38:
            return Query(f"SELECT rid, {', '.join(some() for _ in range(r.choice([1, 1, 2])))} FROM {t}{w}", [], s.tags, False)
        if x < .52:
            c, ty = r.choice([y for y in cols if y[1] in ORDERED])
            e = c if r.random() < .6 else s.expr(ty, cols, 1)
            return Query(f"SELECT rid, {c} FROM {t}{w} ORDER BY {e}{r.choice(['', ' DESC', ' NULLS FIRST', ' DESC NULLS LAST'])}, rid{r.choice(['', '', ' LIMIT 5'])}", [], s.tags, True)
        if x < .72:
            name, args, _ = r.choice([y for y in s.cat["aggregates"] if {q for _, q in cols} & set(y[1])] or s.cat["aggregates"])
            c = r.choice([y for y, q in cols if q in ORDERED])
            agg = f"{quoted(name)}({', '.join(s.expr(a, cols, 1) for a in args)} ORDER BY rid){r.choice(['', '', f' FILTER (WHERE {s.cond(cols)})'])}"
            if r.random() < .3:
                return Query(f"SELECT {agg}, count(DISTINCT {c}) FROM {t}{w}", [], s.tags, False)
            return Query(f"SELECT {c}, {agg}, count(*) FROM {t}{w} GROUP BY {c}", [], s.tags, False)
        if x < .8:
            c, ty = r.choice([y for y in cols if y[1] in ORDERED])
            return Query(f"SELECT {r.choice(['DISTINCT ', ''])}{c} FROM {t}{w} {r.choice(['UNION', 'UNION ALL', 'INTERSECT', 'EXCEPT'])} SELECT {s.expr(ty, cols, 1)} FROM {t}", [], s.tags, False)
        if x < .92:
            both = [(f"p.{c}", ty) for c, ty in s.sc.tables["a1"]] + [(f"q.{c}", ty) for c, ty in s.sc.tables["a2"]]
            on = "p.k = q.k" if r.random() < .8 else s.expr("bool", both, 2)
            return Query(f"SELECT p.rid, q.rid, {s.expr(r.choice(both)[1], both, 1)} FROM a1 p {r.choice(['JOIN', 'LEFT JOIN', 'FULL JOIN'] if 'p.k = ' in on else ['JOIN', 'LEFT JOIN'])} a2 q ON {on}{f' WHERE {s.cond(both)}' if r.random() < .3 else ''}", [], s.tags, False)
        name, args, _ = r.choice(s.cat["srf"])
        call = f"{quoted(name)}({', '.join(s.expr(a, cols, 1) for a in args)})"
        return Query(f"SELECT rid, {call} FROM {t}{w}" if r.random() < .5 else f"SELECT rid, f.* FROM {t}, LATERAL {call} WITH ORDINALITY f{w}", [], s.tags, False)

    # -- nodes
    def pred(s, a=""):
        r = s.r
        return r.choice([lambda: f"{a}x = {r.randrange(50)}", lambda: f"{a}y = {r.randrange(40)}", lambda: f"{a}z < {r.randrange(1, 30)}", lambda: f"{a}s = 'w{r.randrange(33)}'", lambda: f"{a}j @> '{{\"a\": {r.randrange(6)}}}'", lambda: f"{a}rid BETWEEN {(b := r.randrange(300))} AND {b + r.choice([3, 40, 400])}",
                         lambda: f"{a}g = {r.randrange(140)}", lambda: f"{a}v > {r.randrange(45)}", lambda: f"{a}s LIKE 'w1%'", lambda: f"{a}x IN ({r.randrange(50)}, {r.randrange(50)}, {r.randrange(50)})", lambda: f"{a}s ~ '^w2[0-5]$'", lambda: f"{a}z IS NULL", lambda: f"{a}x + {a}y = {r.randrange(80)}",
                         lambda: f"{a}s SIMILAR TO 'w(1|2)_'", lambda: f"({a}x, {a}y) > ({r.randrange(50)}, {r.randrange(40)})", lambda: f"{a}s ILIKE 'W3%'", lambda: f"{a}j ? 'b'"])()

    def where(s, a=""):
        n = s.r.choice([1, 2, 2, 3])
        ps = [s.pred(a) for _ in range(n)]
        return s.r.choice([" AND ", " AND ", " OR "]).join(ps)

    def frame(s):
        r = s.r
        kind = r.choice(["ROWS", "RANGE", "GROUPS"])
        n = lambda: str(r.choice([0, 1, 2, 5]))
        lo = r.choice(["UNBOUNDED PRECEDING", f"{n()} PRECEDING", "CURRENT ROW", f"{n()} FOLLOWING"])
        hi = r.choice(["UNBOUNDED FOLLOWING", f"{n()} FOLLOWING"] + (["CURRENT ROW"] if "FOLLOWING" not in lo else []) + ([f"{n()} PRECEDING"] if "PRECEDING" in lo else []))
        return f"{kind} BETWEEN {lo} AND {hi}{r.choice(['', '', ' EXCLUDE CURRENT ROW', ' EXCLUDE TIES', ' EXCLUDE GROUP', ' EXCLUDE NO OTHERS'])}"

    def nodes(s):
        r = s.r
        q = lambda text, ordered=False, dml=None: Query(text, [], s.tags, ordered, dml)
        k = r.randrange(16)
        if k == 0:
            tid = lambda: f"'({r.randrange(12)},{r.randrange(1, 60)})'"
            return q(r.choice([f"SELECT rid FROM b1 WHERE ctid = {tid()}", f"SELECT rid FROM b1 WHERE ctid = ANY (ARRAY[{tid()}, {tid()}]::tid[])", f"SELECT count(*), min(rid), max(rid) FROM b1 WHERE ctid > {tid()} AND ctid <= {tid()}",
                               f"SELECT rid FROM b1 WHERE ctid < '(1,20)' AND {s.where()}", "SELECT p.rid, q.rid FROM b1 p JOIN b1 q ON p.ctid = q.ctid WHERE p.x = 3", "SELECT rid, ctid FROM b2 WHERE ctid >= '(0,50)'", f"SELECT count(*) FROM b1 WHERE ctid = {tid()} OR {s.pred()}"]))
        if k in (1, 2):
            return q(f"SELECT rid, x, y, g, v FROM b1 WHERE {s.where()}")
        if k == 3:
            if r.random() < .3:
                return q(f"SELECT count(*), sum(x), max(g), min(v) FROM b1 WHERE {s.where()}")
            c = r.choice(["x", "y", "s", "v", "g"])
            return q(f"SELECT {c}, count(*), sum(z), bool_or(x > 20), string_agg(DISTINCT s, ',' ORDER BY s) FROM b1 WHERE {s.where()} GROUP BY {r.choice([c, c, f'ROLLUP ({c}, y)'])}" + r.choice(["", f" HAVING count(*) > {r.randrange(5)}"]))
        if k == 4:
            o = r.choice(["x", "y DESC", "z NULLS FIRST", "s", "x, y"])
            return q(f"SELECT {o.split()[0].rstrip(',')} FROM b1 WHERE {s.where()} ORDER BY {o} FETCH FIRST {r.choice([1, 3, 10])} ROWS WITH TIES", True)
        if k in (5, 6):
            f = r.choice(["count(*)", "sum(z)", "first_value(rid)", "last_value(rid)", "nth_value(rid, 2)", "array_agg(rid)", "max(z)", "min(s)", "avg(y)"])
            o = r.choice(["x", "y", "z", "x DESC"])
            fr = s.frame()
            total = fr.startswith("ROWS") or "value" in f or "array" in f
            return q(f"SELECT rid, {f} OVER w, {r.choice(['rank()', 'dense_rank()', 'percent_rank()', 'cume_dist()', 'count(*)'])} OVER (w2) FROM b1 WHERE rid < {r.choice([30, 200])} WINDOW w AS (PARTITION BY {r.choice(['y % 3', 's', 'x % 2, y % 2'])} ORDER BY {'rid' if total else o} {fr}), w2 AS (PARTITION BY y % 4 ORDER BY {o})")
        if k == 7:
            return q(r.choice([f"SELECT rid, generate_series(1, x % 4), unnest(ARRAY[y, z]) FROM b1 WHERE {s.pred()}", f"SELECT rid, jsonb_array_elements(j -> 'b') FROM b1 WHERE {s.pred()}", f"SELECT x, unnest(array_agg(rid ORDER BY rid)) FROM b1 WHERE {s.pred()} GROUP BY x",
                               f"SELECT DISTINCT generate_series(1, x % 5) FROM b1 WHERE {s.where()}", f"SELECT rid, (regexp_matches(s, '(\\d)', 'g'))[1] FROM b1 WHERE {s.pred()}", f"SELECT count(*), generate_series(1, 3) FROM b1 WHERE {s.where()}", f"SELECT rid, generate_series(1, 3) g FROM b1 WHERE {s.pred()} ORDER BY rid, g DESC LIMIT 7"]))
        if k == 8:
            return q(r.choice([f"SELECT * FROM ROWS FROM (generate_series(1, {r.randrange(6)}), unnest(ARRAY['a', 'b', 'c'])) WITH ORDINALITY f(a, b, n)", f"SELECT b.rid, f.* FROM b1 b, ROWS FROM (generate_series(1, b.x % 3), jsonb_array_elements_text(b.j -> 'b')) WITH ORDINALITY f(a, b, n) WHERE {s.pred('b.')}",
                               f"SELECT f.a, count(*) FROM b1, LATERAL unnest(string_to_array(s, 'w'), ARRAY[x, y]) WITH ORDINALITY f(a, b, n) WHERE {s.pred()} GROUP BY 1", f"SELECT b.rid, e.key, e.value FROM b1 b LEFT JOIN LATERAL jsonb_each(j) e ON e.value <> '1' WHERE {s.pred('b.')}"]))
        if k == 9:
            return q(r.choice([
                f"SELECT b.rid, t.* FROM b1 b, JSON_TABLE(b.j, '$' COLUMNS (n FOR ORDINALITY, a int PATH '$.a', e int EXISTS PATH '$.c', NESTED PATH '$.b[*]' COLUMNS (m FOR ORDINALITY, b int PATH '$'))) t WHERE {s.pred('b.')}",
                f"SELECT t.a, count(*), sum(b.rid) FROM b1 b LEFT JOIN JSON_TABLE(b.j, '$.b[*]' COLUMNS (a text PATH '$' DEFAULT 'x' ON EMPTY)) t ON t.a <> '1' WHERE {s.pred('b.')} GROUP BY 1",
                f"SELECT b.rid, x.* FROM b1 b, XMLTABLE('/r/i' PASSING xmlelement(name r, xmlelement(name i, b.x), xmlelement(name i, b.y)) COLUMNS n FOR ORDINALITY, v int PATH '.') x WHERE {s.pred('b.')}",
                f"SELECT rid, JSON_VALUE(j, '$.a' RETURNING int), JSON_QUERY(j, '$.b' WITH WRAPPER), JSON_EXISTS(j, '$.b[*] ? (@ > 1)'), JSON_OBJECT('k': x, 's': s ABSENT ON NULL), JSON_ARRAY(x, z NULL ON NULL) FROM b1 WHERE {s.pred()}",
                f"SELECT y, JSON_ARRAYAGG(x ORDER BY rid), jsonb_object_agg(rid, s) FROM b1 WHERE {s.where()} GROUP BY y"]))
        if k == 10:
            start = r.randrange(9)
            tail = r.choice(["SEARCH DEPTH FIRST BY b SET o", "SEARCH BREADTH FIRST BY b SET o", "CYCLE b SET c USING p", "CYCLE a, b SET c TO 'Y' DEFAULT 'N' USING p", "SEARCH DEPTH FIRST BY a, b SET o CYCLE b SET c USING p"])
            return q(f"WITH RECURSIVE t(a, b, n) AS (SELECT a, b, 1 FROM edge WHERE a = {start} UNION ALL SELECT e.a, e.b, n + 1 FROM t JOIN edge e ON e.a = t.b WHERE n < {r.choice([3, 4, 5])}) {tail} SELECT * FROM t" + (" ORDER BY o, a, b" if " o" in tail else ""))
        if k == 11:
            lock = r.choice(["FOR UPDATE", "FOR NO KEY UPDATE", "FOR SHARE", "FOR KEY SHARE", "FOR UPDATE SKIP LOCKED", "FOR UPDATE NOWAIT", "FOR UPDATE OF b"])
            return q(r.choice([f"SELECT b.rid, b.x FROM b1 b WHERE {s.where('b.')} ORDER BY b.rid LIMIT {r.choice([1, 4, 9])} {lock}", f"SELECT b.rid, e.w FROM b2 b JOIN edge e ON e.a = b.y {lock}", f"SELECT b.rid FROM b2 b WHERE b.y IN (SELECT a FROM edge WHERE w > {r.randrange(20)}) {lock}",
                               f"SELECT b.rid, e.w FROM b2 b LEFT JOIN edge e ON e.b = b.y FOR UPDATE OF b"]), False)
        if k in (12, 13):
            n = r.randrange(101)
            up = r.choice(["DO NOTHING", f"(x) DO UPDATE SET y = b2.y + excluded.y, t = excluded.t", f"(x) DO UPDATE SET t = 'u' WHERE b2.y < {r.randrange(7)}", "(x) DO NOTHING"])
            ch = r.choice([f"INSERT INTO b2 (x, y, t) SELECT i, i % 5, 'n' FROM generate_series({n}, {n + r.randrange(1, 9)}) i ON CONFLICT {up} RETURNING x, y, t", f"INSERT INTO b2 (x, y) VALUES ({n}, 1), ({n + 200}, 2) ON CONFLICT {up} RETURNING x, y, xmax = 0",
                           f"UPDATE b2 SET y = b2.y + 1, t = b1.s FROM b1 WHERE b1.rid = b2.x AND {s.pred('b1.')} RETURNING b2.x, old.y, new.y, t", f"DELETE FROM b2 WHERE y = {r.randrange(7)} RETURNING x, y", f"DELETE FROM b2 WHERE ctid IN (SELECT ctid FROM b2 WHERE y > {r.randrange(7)} ORDER BY x LIMIT 3) RETURNING x",
                           f"MERGE INTO b2 USING (SELECT DISTINCT a, max(w) w FROM edge GROUP BY a) e ON e.a = b2.x WHEN MATCHED AND e.w > {r.randrange(22)} THEN UPDATE SET y = e.w WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN INSERT (x, y) VALUES (e.a, e.w) RETURNING merge_action(), b2.x, b2.y",
                           f"WITH d AS (DELETE FROM b2 WHERE y = {r.randrange(7)} RETURNING *), i AS (INSERT INTO b2 (x, y, t) SELECT x + 1000, y, t FROM d RETURNING x) SELECT count(*), min(x) FROM i"])
            return q(ch, False, "SELECT x, y, t FROM b2 ORDER BY x; SELECT * FROM log")
        if k == 14:
            m = r.choice(["BERNOULLI", "SYSTEM"])
            return q(r.choice([f"SELECT count(*), sum(rid) FROM b1 TABLESAMPLE {m} ({r.choice([0, 100])}) WHERE {s.pred()}", f"SELECT count(*) FROM b1 TABLESAMPLE BERNOULLI ({r.choice([10, 50])}) REPEATABLE ({r.randrange(5)})", f"SELECT p.rid FROM b1 p TABLESAMPLE {m} (100) JOIN edge e ON e.w = p.rid"]))
        name = r.choice(["percentile_cont(0.5)", "percentile_disc(0.3)", "mode()", "percentile_disc(ARRAY[0.1, 0.9])", "percentile_cont(ARRAY[0.25, 0.75])", "rank(5)", "dense_rank(7)", "cume_dist(3)"])
        return q(f"SELECT y % 5, {name} WITHIN GROUP (ORDER BY {r.choice(['x', 'z', 'z DESC'])}), regr_slope(x, z)::numeric(12, 8), corr(x, y)::numeric(12, 8), var_pop(x), stddev(z), bit_and(x), bit_xor(y), every(x > 3) FROM b1 WHERE {s.where()} GROUP BY 1")


def quoted(name):
    return f'"{name}"' if name in KEYWORDS or not name.isidentifier() else name
