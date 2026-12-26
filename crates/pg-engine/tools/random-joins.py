#!/usr/bin/env python3
"""Random joins on PostgreSQL 18.6 and an engine: the same rows, or it says which not.

    tools/random-joins.py <roll-engine binary> [<seed>[-<seed>]] [--n <queries a seed>] [--cpus <list>] [--shapes wide]
    tools/random-joins.py --ports <18.6's>,<the engine's> [<seed>[-<seed>]] [--n ..] [--shapes ..] [--seconds <n>] [--keep <file>]

Each query joins two to five small tables: inner, outer, LATERAL, semi and anti joins, views,
sub-selects, a partitioned table, constants on keys (some as parameters), under random planner
settings, parallel plans among them. Most select none of the columns they join on: a select list
that has them hides a column read from the wrong place, and comparison sets written by hand
nearly always have them. Rows are compared as multisets, errors by SQLSTATE. A query over 1.5 s
on either side is left out and counted.

--shapes wide: other tables besides (partitioned, inherited, numeric, domain and collated keys, expression and
partial indexes) and other queries: groupings, DISTINCT, windows and set operations over joins, sub-selects in the
select list, CTEs, statements prepared and run with several values, and changes by a join (UPDATE FROM, DELETE USING,
MERGE, INSERT SELECT), each with the table after it. Rows are compared in order where the query asks for one.

Where a query differs, 18.6 runs it again with other plans (PGSETS). When one of those gives the
engine's answer, 18.6 has more than one (a run-time error only the rows of one plan reach, a bug of
18.6): the query is listed as "also", with the setting, and isn't counted.

Both servers run in containers of their own (removed at the end) with autovacuum off. Exit
status 1 when some query differs (each is printed with its settings, to run by hand), and when a seed compared less than
half of its queries, because 18.6 was gone or refused them.
A seed of 2,500 queries takes about 40 s. `tests/random_joins.rs` is the small fixed set the
gate runs, which needs no PostgreSQL. With a checked build (`--profile verify-checked`) the
engine's own assertions count too: every plan node's rows are as wide as its plan says
(`exec/widths.rs`).

--ports: on two servers that run already and take postgres without a password, each seed in a database of its own, with
the psql on the PATH (16 or newer); no Docker. --seconds: no new seed after that long. --keep: every difference as a
line of JSON.
"""
import collections, json, os, random, re, subprocess as sp, sys, tempfile, time

TOOLS = os.path.dirname(os.path.abspath(__file__))
PG = "postgres@sha256:77f585114c32fbca283dc835b0596f4e52b51b4c6662d7810b2f4084f60a1873"
DEBIAN = "debian@sha256:62bd423aeee912639ca8ee681c2b762cb3e25137e0a92b20be455898a9f034ad"

# (name, rows): every table has id (pk or plain), k (repeats, NULLs), u (a shuffle), v text, w int = id*10+table
T={'t0':100,'t1':100,'t2':300,'t3':12,'t4':2500,'t5':0,'n0':80,'p0':200}
# (Mixed integer types: a class's `=` between them may be no clause's.)
MIX={'t1':('int','bigint'),'t4':('bigint','int'),'t2':('smallint','int')}
def schema():
    o=[]
    for i,(t,c) in enumerate(T.items()):
        pk='' if t=='n0' else ' PRIMARY KEY'
        part=' PARTITION BY RANGE (id)' if t=='p0' else ''
        ku=MIX.get(t,('int','int')); o.append(f"CREATE TABLE {t} (id int{pk}, k {ku[0]}, u {ku[1]}, v text, w int){part};")
        if part: o+=[f"CREATE TABLE p0a PARTITION OF p0 FOR VALUES FROM (MINVALUE) TO (90);",f"CREATE TABLE p0b PARTITION OF p0 FOR VALUES FROM (90) TO (MAXVALUE);"]
        if c: o.append(f"INSERT INTO {t} SELECT g, CASE WHEN g%7=0 THEN NULL ELSE (g*{3+i})%{max(4,c//5)} END, (g*37)%{c}+1, 'v'||g%9||'_{t}', g*10+{i} FROM generate_series(1,{c}) g;")
        if t in('t2','t4','t1'): o.append(f"CREATE INDEX {t}_k ON {t}(k);")
        if t in('t0','t4'): o.append(f"CREATE INDEX {t}_u ON {t}(u, k);")
        if t=='t4': o.append("DELETE FROM t4 WHERE id%50=0;")
        if t!='n0': o.append(f"VACUUM ANALYZE {t};")
    o.append("CREATE VIEW vw AS SELECT a.id, a.k, a.u, b.v, a.w FROM t0 a LEFT JOIN t1 b ON a.u=b.id;")
    return o
SETS=['enable_hashjoin','enable_mergejoin','enable_nestloop','enable_seqscan','enable_indexscan','enable_bitmapscan','enable_material','enable_memoize','enable_hashagg','enable_indexonlyscan']
def settings():
    o=['RESET ALL;','SET statement_timeout = 1500;']
    for s in R.sample(SETS,R.choice([0,0,1,2,3])): o.append(f'SET {s} = off;')
    if R.random()<.2: o.append("SET work_mem = '64kB';")
    if R.random()<.25: o+=['SET parallel_setup_cost = 0;','SET parallel_tuple_cost = 0;','SET min_parallel_table_scan_size = 0;','SET min_parallel_index_scan_size = 0;']
    else: o.append('SET max_parallel_workers_per_gather = 0;')
    if R.random()<.15: o.append('SET join_collapse_limit = 1;')
    return o
class Q:
    def __init__(s): s.n=0; s.params=[]; s.par=R.random()<.3
    def const(s,col):
        v=R.randint(1,R.choice([6,11,11,60,100]))
        if s.par and len(s.params)<4: s.params.append(v); return f'${len(s.params)}'
        return str(v)
    def rel(s,depth):
        a=f'r{s.n}'; s.n+=1; x=R.random()
        t=R.choice(['t0','t0','t1','t1','t2','t2','t3','t4','n0','p0','t5','vw']) if R.random()<.95 else 't5'
        if t=='t5' and R.random()<.7: t='t1'
        if x<.86: return f'{t} {a}',[a]
        if x<.90: return f'(SELECT * FROM {t} WHERE {R.choice(["id","u"])} < {R.randint(5,200)}) {a}',[a]
        if x<.94: return f'(SELECT id, k, max(u) u, min(v) v, sum(w)::int w FROM {t} GROUP BY id, k) {a}',[a]
        if x<.97: return f'(SELECT id, k, u, v, w FROM {t} UNION ALL SELECT id, k, u, v, w FROM t3) {a}',[a]
        return f'(VALUES (1,2,3,\'x\',4),(14,1,14,\'y\',140),(NULL,NULL,5,\'z\',6)) {a}(id,k,u,v,w)',[a]
    def key(s): return R.choice(['id','id','id','id','u','u','k'])
    def on(s,l,r,full):
        c=[f'{R.choice(r)}.{s.key()} = {R.choice(l)}.{s.key()}'] if R.random()<.94 or full else []
        while R.random()<.08: c.append(f'{R.choice(r)}.{s.key()} = {R.choice(l)}.{s.key()}')
        if not full:
            if R.random()<.10: c.append(f'{R.choice(l+r)}.{s.key()} = {s.const(0)}')
            if R.random()<.08: c.append(f'{R.choice(r)}.w {R.choice("<>")} {R.choice(l)}.w')
            if R.random()<.06: c.append(f'({R.choice(r)}.k IS NULL OR {R.choice(l)}.u > {R.randint(1,99)})')
        return ' AND '.join(c) or 'true'
    def tree(s,m):
        if m==1: return s.rel(0)
        i=R.choice([m-1,m-1,m-1,R.randint(1,m-1)]); l,la=s.tree(i)
        kind=R.choices(['JOIN','LEFT JOIN','RIGHT JOIN','FULL JOIN','CROSS JOIN'],[40,38,9,8,1])[0]
        if m-i==1 and kind in('JOIN','LEFT JOIN') and R.random()<.09:
            a=f'r{s.n}'; s.n+=1; o=R.choice(la); t=R.choice(['t0','t1','t2','t4'])
            q=R.choice([f'SELECT id, k, u, v, w + {o}.w AS w FROM {t} x WHERE x.id = {o}.{s.key()}',f'SELECT count(*)::int id, min(k) k, max(u) u, min(v) v, sum(w)::int w FROM {t} x WHERE x.k = {o}.{s.key()}',f'SELECT * FROM {t} x WHERE x.u = {o}.{s.key()} ORDER BY id LIMIT 1'])
            return f'{l} {kind} LATERAL ({q}) {a} ON true',la+[a]
        r,ra=s.tree(m-i)
        if ' JOIN ' in r and m-i>1: r=f'({r})'
        if kind=='CROSS JOIN': return f'{l} CROSS JOIN {r}',la+ra
        if len(la)==1 and len(ra)==1 and R.random()<.12:
            return f'{l} {kind} {r} USING ({R.choice(["id","id","u","id, k"])})',la+ra
        return f'{l} {kind} {r} ON {s.on(la,ra,kind=="FULL JOIN")}',la+ra
    def make(s):
        m=R.choices([2,3,4,5],[14,40,28,18])[0]
        if R.random()<.12:
            parts=[s.rel(0) for _ in range(m)]; f=', '.join(p[0] for p in parts); A=[p[1][0] for p in parts]
            w=[f'{A[i]}.{s.key()} = {A[R.randrange(i)]}.{s.key()}' for i in range(1,m)]
        else: f,A=s.tree(m); w=[]
        if R.random()<.8: w.append(f'{R.choice(A)}.{R.choice(["id","id","id","u","k"])} = {s.const(0)}')
        if R.random()<.05: w.append(f'{R.choice(A)}.{s.key()} = {s.const(0)}')
        if R.random()<.12: w.append(f'{R.choice(A)}.{R.choice(["id","v","w"])} IS {R.choice(["","NOT "])}NULL')
        if R.random()<.08: w.append(f'{R.choice(A)}.id < {R.randint(3,120)}')
        if R.random()<.15:
            o=R.choice(A); t=R.choice(['t0','t1','t2','t3','t4']); k=s.key()
            w.append(R.choice([f'EXISTS (SELECT 1 FROM {t} x WHERE x.{s.key()} = {o}.{k})',f'NOT EXISTS (SELECT 1 FROM {t} x WHERE x.{s.key()} = {o}.{k})',f'{o}.{k} IN (SELECT x.{s.key()} FROM {t} x)',f'EXISTS (SELECT 1 FROM {t} x JOIN t1 y ON x.u = y.id WHERE x.{s.key()} = {o}.{k})',f'{o}.{k} NOT IN (SELECT x.id FROM {t} x)']))
        # Mostly one or two columns no clause reads; sometimes the keys too.
        col=lambda: f'{R.choice(A)}.{R.choices(["w","v","id","k","u"],[50,30,7,7,6])[0]}'
        where=(' WHERE '+' AND '.join(w)) if w else ''
        x=R.random(); c=[col() for _ in range(R.choice([1,1,1,2,2,3]))]
        if x<.52: q=f'SELECT {", ".join(c)} FROM {f}{where}'
        elif x<.64: q='SELECT '+', '.join(R.choice(['count({})','max({})','min({})','count(DISTINCT {})']).format(y) for y in c)+f' FROM {f}{where}'
        elif x<.68: q=f'SELECT count(*) FROM {f}{where}'
        elif x<.76:
            g=f'{R.choice(A)}.{s.key()}'; q=f'SELECT count(*), max({c[0]}) FROM {f}{where} GROUP BY {g}'
            if R.random()<.4: q+=f' HAVING {R.choice(["count(*) > 1",f"min({R.choice(A)}.{s.key()}) < 50"])}'
        elif x<.84: q=f'SELECT {", ".join(c)} FROM {f}{where} ORDER BY {R.choice(A)}.{s.key()}, {R.choice(A)}.{s.key()} DESC'
        elif x<.89: q=f'SELECT DISTINCT {", ".join(c)} FROM {f}{where}'
        elif x<.93: q=f'SELECT 1 FROM {f}{where}'
        elif x<.96: q=f"SELECT coalesce({c[0]}::text, 'none'), {c[0]} IS NULL FROM {f}{where}"
        elif x<.98: q=f'SELECT s.a FROM (SELECT {c[0]} AS a, {R.choice(A)}.id AS b FROM {f}{where}) s LEFT JOIN t1 z ON z.id = s.b'
        else: q=f'SELECT {c[0]}, row_number() OVER (ORDER BY {c[0]}) FROM {f}{where}'
        return q


# The other shapes (`--shapes wide`): more tables, of the same five columns in other types, orders,
# collations, partitions and children, and what stands above, beside and inside a join.
#   x1  int keys against numeric, a domain, a C-collated text; expression and partial indexes
#   x2  a numeric key, a float8 u, an ICU-collated varchar
#   pr  range partitions of id, one of them hash partitioned by u; pl  list partitions of k
#   (NULL and a default among them); ph  hash partitions of id, joined partition by partition to
#   pr2  range partitions with pr's bounds; ih  a table with two children, one with its columns in
#   another order
WIDE = {"x1": 150, "x2": 120, "pr": 240, "pr2": 180, "pl": 160, "ph": 200, "ih": 150}


def wide_schema():
    row = lambda i, c, cast="": f"SELECT g{cast}, CASE WHEN g % 6 <> 0 THEN (g * {3 + i}) % {max(5, c // 6)} END, (g * 41) % {c} + 1, 'v' || g % 11, g * 10 + {i} FROM generate_series(1, {c}) g"
    o = ["CREATE DOMAIN dpos AS int CHECK (value >= 0);", "CREATE DOMAIN dtext AS text;"]
    for i, (t, c) in enumerate(WIDE.items()):
        cols = {
            "x1": 'id int PRIMARY KEY, k numeric(8), u dpos, v text COLLATE "C", w int',
            "x2": 'id numeric(8) PRIMARY KEY, k bigint, u float8, v varchar(12) COLLATE "und-x-icu", w int',
        }.get(t, "id int NOT NULL, k int, u int, v dtext, w int")
        by = {"pr": "RANGE (id)", "pr2": "RANGE (id)", "pl": "LIST (k)", "ph": "HASH (id)"}.get(t)
        o.append(f"CREATE TABLE {t} ({cols})" + (f" PARTITION BY {by};" if by else ";"))
        if t in ("pr", "pr2"):
            o += [f"CREATE TABLE {t}_1 PARTITION OF {t} FOR VALUES FROM (MINVALUE) TO (60);",
                  f"CREATE TABLE {t}_2 PARTITION OF {t} FOR VALUES FROM (60) TO (130)" + (" PARTITION BY HASH (u);" if t == "pr" else ";"),
                  f"CREATE TABLE {t}_3 PARTITION OF {t} FOR VALUES FROM (130) TO (200);", f"CREATE TABLE {t}_d PARTITION OF {t} DEFAULT;"]
            if t == "pr":
                o += [f"CREATE TABLE pr_2{m} PARTITION OF pr_2 FOR VALUES WITH (MODULUS 2, REMAINDER {m});" for m in (0, 1)]
        if t == "pl":
            o += ["CREATE TABLE pl_a PARTITION OF pl FOR VALUES IN (0, 1, 2, 3, 4, 5);", "CREATE TABLE pl_n PARTITION OF pl FOR VALUES IN (NULL, 6, 7);",
                  "CREATE TABLE pl_d PARTITION OF pl DEFAULT;"]
        if t == "ph":
            o += [f"CREATE TABLE ph_{m} PARTITION OF ph FOR VALUES WITH (MODULUS 3, REMAINDER {m});" for m in range(3)]
        if t == "ih":
            o += ["CREATE TABLE ih_1 () INHERITS (ih);", "CREATE TABLE ih_2 (w int, v dtext, extra int DEFAULT 7, u int, k int, id int NOT NULL);", "ALTER TABLE ih_2 INHERIT ih;"]
            o += [f"INSERT INTO {ch} (id, k, u, v, w) SELECT * FROM ({row(i, c)}) s(id, k, u, v, w) WHERE id % 3 = {m};" for m, ch in enumerate(("ih", "ih_1", "ih_2"))]
        else:
            o.append(f"INSERT INTO {t} {row(i, c)};")
    o += ["CREATE INDEX ON x1 ((k + 1));", "CREATE INDEX ON x1 (lower(v));", "CREATE INDEX ON x1 (u) WHERE k IS NOT NULL;", "CREATE UNIQUE INDEX ON x1 (u) WHERE w > 700;", "CREATE INDEX ON x1 (v, u);",
          "CREATE INDEX ON x2 (v);", "CREATE INDEX ON x2 (k) WHERE id < 60;", "CREATE INDEX ON x2 ((u::int));", "ALTER TABLE pr ADD PRIMARY KEY (id, u);", "CREATE INDEX ON pr2 (id);", "ALTER TABLE ph ADD PRIMARY KEY (id);",
          "CREATE INDEX ON pl (u);", "CREATE INDEX ON pl (k, id);", "CREATE INDEX ON ih (id);", "CREATE INDEX ON ih_1 (id);", "CREATE UNIQUE INDEX ON ih_2 (id);",
          "DELETE FROM pr WHERE id % 40 = 0;", "UPDATE x1 SET w = w WHERE id % 9 = 0;"]
    return o + [f"VACUUM ANALYZE {t};" for t in WIDE]


WIDE_SETS = ["enable_partitionwise_join", "enable_partitionwise_aggregate"]
MORE_SETS = ["enable_sort", "enable_incremental_sort", "enable_partition_pruning", "enable_group_by_reordering", "enable_distinct_reordering",
             "enable_self_join_elimination", "enable_presorted_aggregate", "enable_parallel_hash", "enable_parallel_append", "enable_gathermerge"]


class W(Q):
    """A query of the wide shapes; `ordered`: its rows have one order."""

    def __init__(s):
        super().__init__()
        s.ordered = s.par = False

    def rel(s, depth):
        t = R.choice([*WIDE] * 2 + ["t0", "t1", "t2", "p0", "n0"])
        a = f"r{s.n}"
        s.n += 1
        x = R.random()
        if x < .84:
            return f"{t} {a}", [a]
        num = "id::int id, k::int k, u::int u, v::text v, w"
        if x < .88:
            return f"(SELECT DISTINCT {num} FROM {t}{s.where_one()}) {a}", [a]
        if x < .92:
            return f"(SELECT max(id)::int id, k::int k, count(*)::int u, min(v::text COLLATE \"C\") v, sum(w)::int w FROM {t} GROUP BY k) {a}", [a]
        if x < .95:
            return f"(SELECT {num} FROM {t} ORDER BY id LIMIT {R.randint(1, 60)}) {a}", [a]
        if x < .98:
            op = R.choice(["UNION ALL", "UNION ALL", "UNION", "EXCEPT", "INTERSECT"])
            return f"(SELECT {num} FROM {t}{s.where_one()} {op} SELECT {num} FROM {R.choice([*WIDE])}{s.where_one()}) {a}", [a]
        return f"(SELECT id::int id, k::int k, u::int u, v::text v, (sum(w) OVER (PARTITION BY k))::int w FROM {t}) {a}", [a]

    def where_one(s):
        return "" if R.random() < .4 else " WHERE " + R.choice([f"id < {R.randint(5, 200)}", f"k = {R.randint(0, 9)}", "k IS NULL", f"u BETWEEN {R.randint(1, 50)} AND {R.randint(40, 200)}", f"v::text = 'v{R.randint(0, 11)}'"])

    def col(s, A, of=("w", "id", "k", "u")):
        return f"{R.choice(A)}.{R.choice(of)}"

    def num(s, A):
        """A number of one display: int columns, and the others made one."""
        return s.col(A, ("w", "w", "id", "k", "u")) + "::int"

    def text(s, A):
        return R.choice([f"{R.choice(A)}.v::text COLLATE \"C\"", f"lower({R.choice(A)}.v::text) COLLATE \"C\"", f"{s.num(A)}::text"])

    def qual(s, A):
        a, b, x = R.choice(A), R.choice(A), R.randint(0, 120)
        return R.choice([
            f"{a}.id = {x}", f"{a}.k = {x % 20}", f"{a}.u = {x}", f"{a}.id = {x}.0", f"{a}.k + 1 = {x % 20}", f"lower({a}.v) = 'v{x % 12}'", f"{a}.v = 'v{x % 12}'", f"{a}.v LIKE 'v1%'",
            f"{a}.id IN ({x}, {x + 7}, {x + 60})", f"{a}.k = ANY ('{{{x % 9}, NULL, {x % 7}}}')", f"{a}.id BETWEEN {x} AND {x + 70}", f"{a}.k IS NULL", f"{a}.k IS NOT NULL", f"{a}.w > 700",
            f"({a}.k = {x % 9} OR {a}.id = {x})", f"({a}.k = {x % 9} OR {b}.u = {x})", f"({a}.id, {a}.u) > ({x}, {x})", f"{a}.k IS DISTINCT FROM {b}.k", f"coalesce({a}.k, {x % 9}) = {x % 9}",
            f"NOT ({a}.id < {x} AND {b}.id < {x})", f"({a}.k, {a}.u) = ({b}.k, {b}.u)", f"{a}.k = {b}.u", f"{a}.id = {b}.id", f"CASE WHEN {a}.k > 3 THEN {b}.id ELSE 1 END < {x}", f"{a}.id < 60",
            f"nullif({a}.k, {x % 9}) IS NULL", f"{a}.u > (SELECT avg(u::int) FROM {R.choice([*WIDE])})", f"{a}.id = (SELECT max(id) FROM {R.choice([*WIDE])} z WHERE z.k = {b}.k)",
            f"{a}.id NOT IN (SELECT id FROM {R.choice([*WIDE])} z WHERE z.u < {x})", f"{a}.k NOT IN (SELECT k FROM {R.choice([*WIDE])} z WHERE z.id < {x % 9})", f"{a}.u < ALL (SELECT u FROM {R.choice([*WIDE])} z WHERE z.k = {b}.k)",
            f"EXISTS (SELECT 1 FROM {R.choice([*WIDE])} z WHERE z.id = {a}.id AND z.u > {b}.k)", f"NOT EXISTS (SELECT 1 FROM {R.choice([*WIDE])} z JOIN x1 y ON y.id = z.u WHERE z.k = {a}.k)",
            f"({a}.id, {a}.k) IN (SELECT id, k FROM {R.choice([*WIDE])})", f"{a}.v = (SELECT min(v) FROM {R.choice(['x1', 'pr', 'pl'])} z WHERE z.id = {a}.u)"])

    def scalar(s, A):
        a, z = R.choice(A), R.choice([*WIDE])
        k = s.key()
        return R.choice([
            f"(SELECT count(*) FROM {z} z WHERE z.{s.key()} = {a}.{k})", f"(SELECT max(z.w) FROM {z} z WHERE z.{s.key()} = {a}.{k})", f"(SELECT sum(z.w) + min({a}.w) FROM {z} z WHERE z.{s.key()} = {a}.{k})",
            f"(SELECT z.w FROM {z} z WHERE z.id = {a}.{k} ORDER BY z.w LIMIT 1)", f"EXISTS (SELECT 1 FROM {z} z WHERE z.{s.key()} = {a}.{k})", f"{a}.{k} IN (SELECT z.{s.key()} FROM {z} z)", f"{a}.{k} IN (SELECT z.{s.key()} FROM {z} z WHERE z.k IS NOT NULL AND z.u IS NOT NULL)",
            f"ARRAY(SELECT z.w FROM {z} z WHERE z.{s.key()} = {a}.{k} ORDER BY 1)", f"(SELECT count(*) FROM {z} z LEFT JOIN x1 y ON y.id = z.k WHERE z.id = {a}.{k} AND y.u IS NULL)", f"{a}.{k} > ANY (SELECT z.{s.key()} FROM {z} z WHERE z.id < 9)"])

    def source(s):
        m = R.choices([1, 2, 3, 4], [16, 46, 28, 10])[0]
        if R.random() < .1 and m > 1:
            parts = [s.rel(0) for _ in range(m)]
            f, A = ", ".join(p[0] for p in parts), [p[1][0] for p in parts]
            w = [f"{A[i]}.{s.key()} = {A[R.randrange(i)]}.{s.key()}" for i in range(1, m)]
        else:
            f, A = s.tree(m)
            w = []
        w += [s.qual(A) for _ in range(R.choice([0, 1, 1, 1, 2]))]
        return f, A, (" WHERE " + " AND ".join(w)) if w else ""

    def agg(s, A):
        x, y = s.num(A), s.num(A)
        g = R.choice(["count(*)", f"count({x})", f"sum({x})", f"max({x})", f"min({s.text(A)})", f"count(DISTINCT {x})", f"sum(DISTINCT {x})", f"array_agg(DISTINCT {x})", f"array_agg({x} ORDER BY {x})",
                      f"max({s.text(A)})", f"bool_or({x} > 50)", f"avg({x})", f"count(({x}, {y}))", f"max({x} + {y})", f"percentile_disc(0.5) WITHIN GROUP (ORDER BY {x})", f"every({x} IS NULL)"])
        return g + (f" FILTER (WHERE {s.num(A)} % 3 = 1)" if R.random() < .15 else "")

    def plain(s):
        """A query of one int and one text column."""
        f, A, w = s.source()
        return f"SELECT {s.num(A)} AS a, {s.text(A)} AS b FROM {f}{w}"

    def select(s):
        f, A, w = s.source()
        x = R.random()
        if x < .22:
            g = [s.num(A) if R.random() < .7 else s.text(A) for _ in range(R.choice([1, 1, 2, 3]))]
            o = R.random()
            by = ", ".join(g)
            if o < .15: by = f"ROLLUP ({by})"
            elif o < .22: by = f"CUBE ({by})"
            elif o < .30: by = f"GROUPING SETS (({by}), ({g[0]}), ())"
            q = f"SELECT {', '.join(R.sample(g, R.randint(0, len(g))) + [s.agg(A) for _ in range(R.choice([1, 1, 2, 3]))])} FROM {f}{w} GROUP BY {by}"
            if R.random() < .3: q += " HAVING " + R.choice(["count(*) > 1", f"max({s.num(A)}) > 40", f"{g[0]} IS NOT NULL", f"count(*) = (SELECT count(*) FROM x1 WHERE id < {R.randint(1, 5)})"])
            return q
        if x < .30:
            return f"SELECT {', '.join(s.agg(A) for _ in range(R.choice([1, 2, 3])))} FROM {f}{w}"
        if x < .40:
            c = [s.num(A), s.text(A), s.num(A)][: R.choice([1, 2, 3])]
            if R.random() < .35:
                s.ordered = True
                return f"SELECT DISTINCT ON ({c[0]}) {', '.join(c)} FROM {f}{w} ORDER BY {', '.join(str(i + 1) for i in range(len(c)))}"
            return f"SELECT DISTINCT {', '.join(c)} FROM {f}{w}"
        if x < .52:
            p, o = s.num(A), s.num(A)
            over = R.choice([f"(PARTITION BY {p} ORDER BY {o})", f"(ORDER BY {o})", f"(PARTITION BY {p})", f"(PARTITION BY {p} ORDER BY {o} RANGE BETWEEN 5 PRECEDING AND CURRENT ROW)", f"(ORDER BY {o} DESC NULLS LAST GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING)"])
            fn = ["count(*)", f"sum({s.num(A)})", f"max({s.num(A)})"] + ([] if "ORDER" not in over else ["rank()", "dense_rank()", "cume_dist()"])
            q = f"SELECT {p} AS a, {o} AS o, {R.choice(fn)} OVER {over} AS x, {R.choice(fn)} OVER {over} AS y FROM {f}{w}"
            return q if R.random() < .6 else f"SELECT a, x FROM ({q}) s WHERE {R.choice(['x = 1', 'a = 3', 'x > 2 AND o < 90', 'a IS NULL'])}"
        if x < .66:
            c = [s.scalar(A) for _ in range(R.choice([1, 1, 2]))] + [s.num(A)] * R.choice([0, 1])
            return f"SELECT {', '.join(c)} FROM {f}{w}"
        if x < .74:
            s.ordered = True
            c = [s.num(A), s.text(A), s.num(A)]
            return f"SELECT {', '.join(c)} FROM {f}{w} ORDER BY {R.choice(['1, 2, 3', '3 DESC, 1, 2', '2, 1 DESC, 3', '1 NULLS FIRST, 3, 2'])}" + R.choice(["", "", f" LIMIT {R.randint(1, 20)}", f" OFFSET {R.randint(0, 9)} LIMIT {R.randint(1, 20)}"])
        if x < .82:
            m = R.choice(["", " MATERIALIZED", " NOT MATERIALIZED"])
            j = R.choice(["JOIN", "LEFT JOIN", "FULL JOIN"])
            return f"WITH c AS{m} (SELECT {s.num(A)} AS a, {s.text(A)} AS b FROM {f}{w}) SELECT p.a, q.b, count(*) FROM c p {j} (SELECT a, min(b) b FROM c GROUP BY a) q ON p.a = q.a{R.choice(['', ' WHERE p.a < 60', ' WHERE q.b IS NULL'])} GROUP BY 1, 2"
        c = [s.num(A), s.text(A), f"{R.choice(A)}.v::text"][: R.choice([1, 2, 3])]
        return f"SELECT {', '.join(c)} FROM {f}{w}"

    def setop(s):
        q = [s.plain() for _ in range(R.choice([2, 2, 3]))]
        op = lambda: R.choice(["UNION", "UNION", "UNION ALL", "UNION ALL", "INTERSECT", "INTERSECT ALL", "EXCEPT", "EXCEPT ALL"])
        t = f"{q[0]} {op()} {q[1]}"
        if len(q) > 2: t = f"({t}) {op()} {q[2]}" if R.random() < .5 else f"{q[2]} {op()} ({t})"
        x = R.random()
        if x < .3:
            s.ordered = True
            return f"{t} ORDER BY {R.choice(['1, 2', '2 DESC, 1'])}" + R.choice(["", f" LIMIT {R.randint(1, 20)}"])
        if x < .55: return f"SELECT a, count(*), max(b) FROM ({t}) s{R.choice(['', ' WHERE a < 40', ' WHERE a = 7', ' WHERE b IS NOT NULL'])} GROUP BY a"
        if x < .75: return f"SELECT s.a, z.w FROM ({t}) s {R.choice(['JOIN', 'LEFT JOIN'])} {R.choice([*WIDE])} z ON z.id = s.a{R.choice(['', ' WHERE s.a = 9', ' WHERE s.a < 30'])}"
        return t

    def dml(s):
        """A change by a join: what it changed, and the table after it; rolled back."""
        t = R.choice(["x1", "x2", "pr", "pl", "ph", "ih", "t0", "t2"])
        f, A, w = s.source()
        on = f"d.{s.key()} = {R.choice(A)}.{s.key()}"
        w = f"{w} AND {on}" if w else f" WHERE {on}"
        if R.random() < .3: w += " AND " + s.qual(["d"] + A)
        after = f"SELECT count(*), sum(w), sum(k), sum(id), count(v) FROM {t}"
        x = R.random()
        if x < .32: q = f"UPDATE {t} d SET w = d.w + 1, {R.choice(['k = d.k', 'k = d.u', 'k = NULL', 'v = d.v'])} FROM {f}{w} RETURNING d.id, old.w, new.w"
        elif x < .42: q = f"UPDATE {t} d SET w = (SELECT count(*) FROM {f}{w}) WHERE {s.qual(['d'])} RETURNING d.id, d.w"
        elif x < .66: q = f"DELETE FROM {t} d USING {f}{w} RETURNING d.id, d.w"
        elif x < .74: q = f"DELETE FROM {t} d WHERE {s.qual(['d'])} AND {s.qual(['d'])} RETURNING d.id, d.k"
        elif x < .92:
            k = R.choice(["id", "u"])
            src = f"(SELECT {R.choice(A)}.{k}::int AS a, max({s.num(A)}) AS b FROM {f} GROUP BY 1) q"
            acts = R.sample([f"WHEN MATCHED AND q.b > {R.randint(1, 900)} THEN UPDATE SET w = q.b", "WHEN MATCHED THEN DELETE", "WHEN NOT MATCHED BY SOURCE AND d.w > 500 THEN DELETE", "WHEN NOT MATCHED BY SOURCE THEN UPDATE SET w = -1",
                             "WHEN NOT MATCHED AND q.a IS NOT NULL THEN INSERT (id, k, u, v, w) VALUES (q.a + 1000, 1, q.a, 'new', q.b)", "WHEN MATCHED THEN DO NOTHING"], R.choice([1, 2, 3]))
            acts.sort(key=lambda a: "AND" not in a.split("THEN")[0].replace("BY SOURCE AND", "AND"))
            q = f"MERGE INTO {t} d USING {src} ON d.{k} = q.a {' '.join(acts)} RETURNING merge_action(), d.id, d.w"
        else: q = f"INSERT INTO {t} SELECT {R.choice(A)}.id::int + 5000, min({s.num(A)}), 1, 'i', count(*) FROM {f}{w.replace('d.', A[0] + '.')} GROUP BY 1 RETURNING id, k, w"
        return f"BEGIN; {q}; {after}; ROLLBACK"

    def prepared(s):
        """One statement kept and run with several values."""
        f, A, w = s.source()
        a = R.choice(A)
        ty = R.choice(["int", "int", "bigint", "numeric"])
        w += (" AND " if w else " WHERE ") + f"{a}.{s.key()} {R.choice(['=', '=', '=', '<'])} $1" + (f" AND {R.choice(A)}.{s.key()} = $1" if R.random() < .2 else "") + (f" AND ($2 IS NULL OR {R.choice(A)}.k = $2)" if R.random() < .3 else "")
        q = R.choice([f"SELECT {s.num(A)}, {s.text(A)} FROM {f}{w}", f"SELECT {s.agg(A)} FROM {f}{w}", f"SELECT {s.num(A)}, {s.agg(A)} FROM {f}{w} GROUP BY 1"])
        two = "$2" in q
        val = lambda: R.choice([str(R.randint(0, 90)), str(R.randint(0, 9)), "NULL"] if R.random() < .3 else [str(R.randint(0, 90))])
        runs = "; ".join(f"EXECUTE p({', '.join(val() for _ in range(1 + two))})" for _ in range(R.choice([2, 3, 7])))
        return f"PREPARE p({ty}{', int' if two else ''}) AS {q}; {runs}; DEALLOCATE p"

    def make(s):
        x = R.random()
        return s.select() if x < .62 else s.setop() if x < .76 else s.dml() if x < .90 else s.prepared()


# Settings that give 18.6 other plans for a query that differs.
PGSETS = ["enable_hashjoin = off; SET enable_hashagg = off", "enable_mergejoin = off; SET enable_sort = off", "enable_nestloop = off",
          "enable_nestloop = off; SET enable_indexscan = off", "enable_seqscan = off; SET enable_hashjoin = off; SET enable_mergejoin = off",
          "join_collapse_limit = 1; SET from_collapse_limit = 1", "enable_material = off; SET enable_memoize = off"]


def others(queries, bad, shapes, pg, cpus):
    """What 18.6 gives for each of the `bad` queries under each of PGSETS: {query: [(setting, rows)]}."""
    lines, n = schema() + (wide_schema() if shapes == "wide" else []), len(PGSETS)
    for at, i in enumerate(bad):
        for k, s in enumerate(PGSETS):
            lines += queries[i][0] + [f"SET {s};", f"\\qecho @@{at * n + k}", queries[i][1]]
    rows = answers(pg, "\n".join(lines) + "\n", cpus) if bad else {}
    return {i: [(s, rows.get(at * n + k, ["none"])) for k, s in enumerate(PGSETS)] for at, i in enumerate(bad)}


def script(seed, n, shapes="joins"):
    """The queries of a seed: the schema, and per query its settings, its text (psql's) and
    whether its rows have one order."""
    global R
    R = random.Random(seed)
    out, now = [], []
    while len(out) < n:
        if len(out) % 25 == 0:
            now = settings()
            if shapes == "wide":
                now += [f"SET {s} = on;" for s in WIDE_SETS if R.random() < .4] + [f"SET {s} = off;" for s in MORE_SETS if R.random() < .1]
                now += R.choice([[], [], ["SET plan_cache_mode = force_generic_plan;"], ["SET plan_cache_mode = force_custom_plan;"]])
        if shapes == "wide":
            q = W()
            text = q.make()
            out.append((list(now), text + ";", q.ordered))
            continue
        q = Q()
        text = q.make()
        if any(f"${i + 1}" not in text for i in range(len(q.params))):
            continue
        out.append((list(now), text + (" \\bind " + " ".join(map(str, q.params)) + " \\g" if q.params else ";"), False))
    lines, last = schema() + (wide_schema() if shapes == "wide" else []), None
    for i, (s, q, _) in enumerate(out):
        if s != last:
            lines += s
            last = s
        lines += [f"\\qecho @@{i}", q]
    return out, "\n".join(lines) + "\n"


def sh(*args):
    return sp.run(args, capture_output=True, text=True)


def answers(binary, text, cpus):
    """The rows each query gives on a server of its own: `binary`, or PostgreSQL (None); or on the one on port `binary`."""
    if isinstance(binary, int):
        psql = ["psql", "-X", "-qAt", "-F", "|", "-P", "null=\\N", "-v", "VERBOSITY=sqlstate", "-h", "127.0.0.1", "-p", str(binary), "-U", "postgres"]
        db = f"rj_{os.getpid()}"
        sh(*psql, "-c", f"DROP DATABASE IF EXISTS {db}", "-c", f"CREATE DATABASE {db}")
        try:
            return parse(sp.run([*psql, "-d", db], input=text, stdout=sp.PIPE, stderr=sp.STDOUT, text=True, errors="replace").stdout)
        finally:
            sh(*psql, "-c", f"DROP DATABASE IF EXISTS {db} WITH (FORCE)")
    port = sh(TOOLS + "/ports.sh", "take", str(os.getpid()), "1").stdout.strip()
    name = f"random-joins-{port}"
    base = ["docker", "run", "--network", "host", "--cpuset-cpus", cpus]
    with tempfile.TemporaryDirectory(prefix="random-joins-", ignore_cleanup_errors=True) as d:
        os.chmod(d, 0o777)
        if binary is None:
            cmd = base + ["-d", "--name", name, "--memory", "4g", "--shm-size", "1g", "-e", "POSTGRES_PASSWORD=pw",
                          "-e", "POSTGRES_INITDB_ARGS=--locale=C --encoding=UTF8", PG,
                          "-c", f"port={port}", "-c", "listen_addresses=127.0.0.1", "-c", "autovacuum=off", "-c", "fsync=off"]
        else:
            cmd = base + ["-d", "--name", name, "--memory", "6g", "--user", f"{os.getuid()}:{os.getgid()}",
                          "-v", f"{binary}:/roll-engine:ro", "-v", f"{d}:/data", "-v", "/usr/share/zoneinfo:/usr/share/zoneinfo:ro",
                          "-e", "TMPDIR=/data", DEBIAN, "/roll-engine", "--data", "/data", "--listen", f"127.0.0.1:{port}",
                          "--password", "pw", "--no-sync", "-c", "autovacuum=off"]
        psql = base + ["--rm", "-i", "-e", "PGPASSWORD=pw", "--entrypoint", "sh", PG, "-c",
                       f"exec psql -X -qAt -F '|' -P null='\\N' -v VERBOSITY=sqlstate -h 127.0.0.1 -p {port} -U postgres 2>&1"]
        try:
            r = sh(*cmd)
            if r.returncode:
                sys.exit(r.stderr)
            for _ in range(200):
                if sp.run(psql, input="SELECT 1;", capture_output=True, text=True).stdout.strip() == "1":
                    break
                time.sleep(0.3)
            else:
                sys.exit(f"{name} doesn't answer: " + sh("docker", "logs", name).stderr[-2000:])
            out = sp.run(psql, input=text, capture_output=True, text=True).stdout
        finally:
            sh("docker", "rm", "-f", "-v", name)
            sh(TOOLS + "/ports.sh", "release", port)
    return parse(out)


def parse(out):
    found, at = {}, None
    for line in out.split("\n"):
        if line.startswith("@@"):
            at = int(line[2:])
            found[at] = []
        elif at is not None and line:
            found[at].append(line)
    return found


def main():
    args = sys.argv[1:]
    opts = {"--n": "2500", "--cpus": "0-5,18-23", "--shapes": "joins", "--ports": "", "--seconds": "", "--keep": ""}
    for o in opts:
        if o in args:
            i = args.index(o)
            opts[o] = args[i + 1]
            del args[i:i + 2]
    if opts["--ports"]:
        one, two = map(int, opts["--ports"].split(","))
        args.insert(0, "")
    elif args and os.path.isfile(args[0]) and os.access(args[0], os.X_OK):
        one, two = None, os.path.realpath(args[0])
    else:
        sys.exit(__doc__)
    lo, _, hi = (args[1] if len(args) > 1 else str(int(time.time()) % 1000000)).partition("-")
    end = time.time() + float(opts["--seconds"] or "inf")
    keep = open(opts["--keep"], "a") if opts["--keep"] else None
    counts, seed = collections.Counter(), int(lo)
    while seed <= int(hi or lo) and time.time() < end:
        queries, text = script(seed, int(opts["--n"]), opts["--shapes"])
        want = answers(one, text, opts["--cpus"])
        got = answers(two, text, opts["--cpus"])
        slow = {i for i in range(len(queries)) if any("57014" in x for x in want.get(i, []) + got.get(i, []))}
        # 18.6 can crash, too: what comes after it has no answer to compare with.
        gone = lambda x: x is None or any("server closed the connection" in y or "connection to server was lost" in y for y in x)
        there = next((i for i in range(len(queries)) if gone(want.get(i))), len(queries))
        if there < len(queries):
            print(f"18.6 lost the connection at query {there} of seed {seed}; those after it are not compared:\n" + "\n".join(queries[there][0]) + f"\n{queries[there][1]}", flush=True)
            counts["pg-gone"] += 1
        same = lambda i, a, b: a == b if queries[i][2] else sorted(a) == sorted(b)
        bad = [i for i in range(there) if i not in slow and not same(i, want.get(i, ["none"]), got.get(i, ["none"]))]
        also = {}
        for i, o in others(queries, bad, opts["--shapes"], one, opts["--cpus"]).items():
            also.update({i: s for s, x in o if same(i, x, got.get(i, ["none"]))})
        bad = [i for i in bad if i not in also]
        rows = sum(bool(want.get(i)) for i in range(len(queries)))
        print(f"seed {seed}: {len(queries)} queries, {rows} with rows, {len(slow)} left out as slow, {len(bad)} different", flush=True)
        for i in bad:
            print(f"-- query {i}\n" + "\n".join(queries[i][0]) + f"\n{queries[i][1]}\n--   18.6   {want.get(i, [])[:4]}\n--   engine {got.get(i, [])[:4]}")
        for i, s in also.items():
            print(f"-- also query {i}: 18.6 itself gives the engine's {got.get(i, [])[:2]} with SET {s}; {want.get(i, [])[:2]} without\n--   {queries[i][1][:300]}")
        # (Two servers that give nothing, or the same error to everything, differ nowhere.)
        full = sum(i not in slow and not any("ERROR:" in x for x in want.get(i, [])) for i in range(there))
        if 2 * full < len(queries):
            print(f"FAILS: only {full} of the {len(queries)} queries of seed {seed} were compared (18.6 {'gave nothing at all' if not want else f'was gone from query {there} on' if there < len(queries) else 'refused or ran into the time limit at the others'})", flush=True)
            counts["short"] += 1
        counts.update({"queries": len(queries), "compared": full, "with-rows": rows, "different": len(bad), "also": len(also), "pg-slow": sum("57014" in str(want.get(i)) for i in slow)})
        if keep:
            late = [i for i in sorted(slow) if "57014" not in str(want.get(i))]
            lost = [i for i in bad if gone(got.get(i))]
            for i in late + [i for i in bad if i not in lost] + lost[:1]:  # (After a lost connection nothing answers.)
                w, g = want.get(i, []), got.get(i, [])
                b = "slow" if i in late else "crash" if i in lost else "error" if any("ERROR:" in x for x in w + g) else "order" if sorted(w) == sorted(g) else "rows"
                counts[b] += 1
                keep.write(json.dumps(dict(bucket=b, area=opts["--shapes"], seed=seed, i=i, settings=" ".join(queries[i][0]), sql=queries[i][1], ordered=queries[i][2], want=[len(w), w[:40]], got=[len(g), g[:40]])) + "\n")
            keep.flush()
        seed += 1
    if opts["--ports"]:
        print(json.dumps(dict(area=opts["--shapes"], next=seed, counts=counts)))
    if not counts["queries"]:
        print("FAILS: no query was compared")
    sys.exit(1 if counts["different"] or counts["short"] or not counts["queries"] else 0)


if __name__ == "__main__":
    main()
