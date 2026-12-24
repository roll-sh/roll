#!/usr/bin/env python3
"""Random joins on PostgreSQL 18.6 and an engine: the same rows, or it says which not.

    tools/random-joins.py <roll-engine binary> [<seed>[-<seed>]] [--n <queries a seed>] [--cpus <list>]

Each query joins two to five small tables: inner, outer, LATERAL, semi and anti joins, views,
sub-selects, a partitioned table, constants on keys (some as parameters), under random planner
settings, parallel plans among them. Most select none of the columns they join on: a select list
that has them hides a column read from the wrong place, and comparison sets written by hand
nearly always have them. Rows are compared as multisets, errors by SQLSTATE. A query over 1.5 s
on either side is left out and counted.

Both servers run in containers of their own (removed at the end) with autovacuum off. Exit
status 1 when some query differs; each is printed with its settings, to run by hand.
A seed of 2,500 queries takes about 40 s. `tests/random_joins.rs` is the small fixed set the
gate runs, which needs no PostgreSQL. With a checked build (`--profile verify-checked`) the
engine's own assertions count too: every plan node's rows are as wide as its plan says
(`exec/widths.rs`).
"""
import collections, os, random, re, subprocess as sp, sys, tempfile, time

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


def script(seed, n):
    """The queries of a seed: the schema, and per query its settings and its text (psql's)."""
    global R
    R = random.Random(seed)
    out, now = [], []
    while len(out) < n:
        if len(out) % 25 == 0:
            now = settings()
        q = Q()
        text = q.make()
        if any(f"${i + 1}" not in text for i in range(len(q.params))):
            continue
        out.append((list(now), text + (" \\bind " + " ".join(map(str, q.params)) + " \\g" if q.params else ";")))
    lines, last = schema(), None
    for i, (s, q) in enumerate(out):
        if s != last:
            lines += s
            last = s
        lines += [f"\\qecho @@{i}", q]
    return out, "\n".join(lines) + "\n"


def sh(*args):
    return sp.run(args, capture_output=True, text=True)


def answers(binary, text, cpus):
    """The rows each query gives on a server of its own: `binary`, or PostgreSQL (None)."""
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
    opts = {"--n": "2500", "--cpus": "0-5,18-23"}
    for o in opts:
        if o in args:
            i = args.index(o)
            opts[o] = args[i + 1]
            del args[i:i + 2]
    if not args or not os.access(args[0], os.X_OK):
        sys.exit(__doc__)
    lo, _, hi = (args[1] if len(args) > 1 else str(int(time.time()) % 1000000)).partition("-")
    different = 0
    for seed in range(int(lo), int(hi or lo) + 1):
        queries, text = script(seed, int(opts["--n"]))
        want = answers(None, text, opts["--cpus"])
        got = answers(os.path.realpath(args[0]), text, opts["--cpus"])
        slow = {i for i in range(len(queries)) if any("57014" in x for x in want.get(i, []) + got.get(i, []))}
        bad = [i for i in range(len(queries)) if i not in slow and sorted(want.get(i, ["none"])) != sorted(got.get(i, ["none"]))]
        rows = sum(bool(want.get(i)) for i in range(len(queries)))
        print(f"seed {seed}: {len(queries)} queries, {rows} with rows, {len(slow)} left out as slow, {len(bad)} different", flush=True)
        for i in bad:
            print(f"-- query {i}\n" + "\n".join(queries[i][0]) + f"\n{queries[i][1]}\n--   18.6   {want.get(i, [])[:4]}\n--   engine {got.get(i, [])[:4]}")
        different += len(bad)
    sys.exit(1 if different else 0)


main()
